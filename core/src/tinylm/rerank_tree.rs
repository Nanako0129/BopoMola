//! docs/spec/semantic-rerank.md §2.4: the rows the last rerank calls computed, kept so that one more key computes only the new characters.
//!
//! The candidates of a call are the paths of one prefix tree over (context key + candidate). A row of the model depends only on the tokens before it
//! and its position, and every product is row-independent on `Backend::Plain`, so there a kept row is the number a fresh call would compute: the scores are
//! bit for bit those of `rerank_ll_with`. Apple's Accelerate path keeps its own way (`rerank_ll`): its products can round differently with the row count.
//!
//! docs/spec/privacy.md §5.2: the tree goes with the left text exactly as the prediction row's kept prefix does (`TinyLm::forget_pred_prefix`), and
//! `trim_memory` drops it with the scratch it lives in.
use super::*;

/// A sentence split by punctuation is scored in several calls per key, each with its own context: the rows of this many calls stay.
const KEEP_CALLS: u64 = 4;
/// The most rows kept between calls (34 KiB each for the shipped model). When the kept rows and a call's new ones are more, only that call's stay.
const MAX_NODES: usize = 128;
const ROOT: usize = usize::MAX;

/// One token at one position after one exact prefix. Parents always come before their children in `RerankTree::nodes`.
struct Node {
    parent: usize,
    token: u32,
    last_call: u64,
    /// Per layer the K row, then the V row (`d` each).
    kv: Box<[f32]>,
    /// The row after the final LayerNorm, from which the next character is predicted.
    hidden: Box<[f32]>,
    /// The log10 probability of every next character asked so far.
    next: Vec<(u32, f64)>,
}

/// Holds input text (token ids, and rows the text can be looked up from), so no `Debug`; all of it is overwritten before the memory is given back.
pub(super) struct RerankTree {
    /// Boxed: a growing or compacting list moves the pointers and leaves no copy of a token behind.
    nodes: Vec<Box<Node>>,
    call: u64,
    epoch: u64,
}

impl Node {
    /// Adds to `next`; a full list is moved by hand, so that the old one is overwritten before it is given back.
    fn remember(&mut self, token: u32, log_p: f64) {
        if self.next.len() == self.next.capacity() {
            let mut grown = Vec::with_capacity((2 * self.next.len()).max(4));
            grown.extend_from_slice(&self.next);
            wipe_next(&mut self.next);
            self.next = grown;
        }
        self.next.push((token, log_p));
    }

    /// The K and V of layer 0 follow from the token, its position and the public weights alone, so the rows go as well as the ids.
    fn wipe(&mut self) {
        self.token = 0;
        self.kv.fill(0.0);
        self.hidden.fill(0.0);
        wipe_next(&mut self.next);
        // The zeros are written even though the memory is freed right after.
        std::hint::black_box((&self.token, &self.kv, &self.hidden));
    }
}

fn wipe_next(next: &mut [(u32, f64)]) {
    next.fill((0, 0.0));
    std::hint::black_box(next);
}

impl Drop for Node {
    fn drop(&mut self) {
        self.wipe();
    }
}

impl RerankTree {
    fn new(epoch: u64) -> Self {
        Self {
            nodes: Vec::new(),
            call: 0,
            epoch,
        }
    }

    /// Only the text of the current epoch is kept.
    pub(super) fn sync(&mut self, now: u64) {
        if self.epoch != now {
            self.nodes.clear();
            self.epoch = now;
        }
    }

    fn child(&self, parent: usize, token: u32) -> Option<usize> {
        self.nodes
            .iter()
            .position(|n| n.token == token && n.parent == parent)
    }

    /// The nodes along `tokens`, made (without rows yet) where missing.
    fn walk(&mut self, tokens: &[u32]) -> Vec<usize> {
        let mut at = ROOT;
        let path = tokens.iter().map(|&token| {
            at = self.child(at, token).unwrap_or_else(|| {
                self.nodes.push(Box::new(Node {
                    parent: at,
                    token,
                    last_call: 0,
                    kv: Box::default(),
                    hidden: Box::default(),
                    next: Vec::new(),
                }));
                self.nodes.len() - 1
            });
            self.nodes[at].last_call = self.call;
            at
        });
        path.collect()
    }

    fn path_to(&self, node: usize) -> Vec<usize> {
        let mut path = vec![node];
        while self.nodes[path[path.len() - 1]].parent != ROOT {
            path.push(self.nodes[path[path.len() - 1]].parent);
        }
        path.reverse();
        path
    }

    /// Before the rows of this call (whose nodes are `paths`) are computed, so the old and the new ones are never in memory together above the limit.
    fn drop_old(&mut self, paths: &mut [Vec<usize>]) {
        let keep = if self.nodes.len() > MAX_NODES {
            1
        } else {
            KEEP_CALLS
        };
        let oldest = (self.call + 1).saturating_sub(keep);
        // A used node's parent was used in the same call, so no kept node loses its parent.
        let mut kept = 0;
        let moved: Vec<usize> = self
            .nodes
            .iter()
            .map(|n| {
                kept += usize::from(n.last_call >= oldest);
                kept.wrapping_sub(1)
            })
            .collect();
        if kept == self.nodes.len() {
            return;
        }
        self.nodes.retain(|n| n.last_call >= oldest);
        for n in &mut self.nodes {
            if n.parent != ROOT {
                n.parent = moved[n.parent];
            }
        }
        paths.iter_mut().flatten().for_each(|n| *n = moved[*n]);
    }

    /// One call alone can need more rows than are kept: the first ones stay, which hold every parent of theirs.
    fn drop_excess(&mut self) {
        self.nodes.truncate(MAX_NODES);
    }
}

impl TinyLm {
    /// `rerank_ll_with`, computing only what the last calls did not. The same bits only where a row of `be` does not depend on the row count.
    #[cfg(test)]
    pub(super) fn rerank_ll_kept(
        &self,
        be: Backend,
        cands: &[&str],
        k: &str,
    ) -> Result<Vec<f64>, TinyLmError> {
        self.rerank_ll_kept_at(be, cands, k, self.use_eos, None)
    }

    /// `rerank_ll_kept`, gating retention on `planned_epoch` (`pred_epoch` when a `RerankJob` was planned) or the current epochs snapshotted before
    /// tokenization and borrowing `scratch`. Rows computed for an already-cleared epoch never enter `scratch.tree` and are wiped before the slot unlocks.
    pub(super) fn rerank_ll_kept_at(
        &self,
        be: Backend,
        cands: &[&str],
        k: &str,
        append_eos: bool,
        planned_epoch: Option<u64>,
    ) -> Result<Vec<f64>, TinyLmError> {
        self.rerank_ll_kept_with_hook(be, cands, k, append_eos, planned_epoch, || {})
    }

    fn rerank_ll_kept_with_hook(
        &self,
        be: Backend,
        cands: &[&str],
        k: &str,
        append_eos: bool,
        planned_epoch: Option<u64>,
        after_borrow: impl FnOnce(),
    ) -> Result<Vec<f64>, TinyLmError> {
        self.rerank_ll_kept_with_hooks(be, cands, k, append_eos, planned_epoch, || {}, after_borrow)
    }

    fn rerank_ll_kept_with_hooks(
        &self,
        be: Backend,
        cands: &[&str],
        k: &str,
        append_eos: bool,
        planned_epoch: Option<u64>,
        during_seq: impl FnOnce(),
        after_borrow: impl FnOnce(),
    ) -> Result<Vec<f64>, TinyLmError> {
        // Snapshot both epochs before tokenization and before borrowing `scratch`, so a clear
        // arriving during `sequence_inner()` or between `borrow_scratch()` and the lock body (or after
        // a `RerankJob` was planned) cannot leave stale rows retained under the new epoch.
        let pred_at_entry = planned_epoch
            .unwrap_or_else(|| self.pred_epoch.load(std::sync::atomic::Ordering::SeqCst));
        let tree_at_entry = self.tree_epoch.load(std::sync::atomic::Ordering::SeqCst);
        let stale = || {
            self.pred_epoch.load(std::sync::atomic::Ordering::SeqCst) != pred_at_entry
                || self.tree_epoch.load(std::sync::atomic::Ordering::SeqCst) != tree_at_entry
        };
        let seqs = cands
            .iter()
            .map(|c| self.sequence_inner(k, c, append_eos))
            .collect::<Result<Vec<_>, _>>()?;
        during_seq();
        if seqs.iter().all(|(q, st)| q.len() <= *st) {
            return Ok(vec![0.0; seqs.len()]);
        }
        let mut loan = self.borrow_scratch();
        after_borrow();
        let scratch = loan.as_mut();
        // Out of the scratch while it changes, so a panic part way drops it instead of leaving it half computed.
        let mut tree = if stale() {
            let cur_tree = self.tree_epoch.load(std::sync::atomic::Ordering::SeqCst);
            if let Some(t) = scratch.tree.as_mut() {
                t.sync(cur_tree);
                if t.nodes.is_empty() {
                    scratch.tree = None;
                }
            }
            RerankTree::new(tree_at_entry)
        } else {
            let mut t = scratch
                .tree
                .take()
                .unwrap_or_else(|| RerankTree::new(tree_at_entry));
            t.sync(tree_at_entry);
            t
        };
        tree.call += 1;
        let ll = self.score_tree(be, &mut tree, &seqs, scratch);
        if !stale() {
            tree.drop_excess();
            scratch.tree = Some(tree);
        }
        Ok(ll)
    }

    pub(super) fn forget_rerank_tree(&self) {
        self.tree_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        forget_pred_in(&self.scratch, &self.tree_epoch);
    }

    fn score_tree(
        &self,
        be: Backend,
        tree: &mut RerankTree,
        seqs: &[(Vec<u32>, usize)],
        scratch: &mut Scratch,
    ) -> Vec<f64> {
        // The last token of a sequence predicts nothing, so it needs no row.
        let mut paths: Vec<Vec<usize>> = seqs
            .iter()
            .map(|(q, st)| {
                if q.len() > *st {
                    tree.walk(&q[..q.len() - 1])
                } else {
                    Vec::new()
                }
            })
            .collect();
        tree.drop_old(&mut paths);
        // The new nodes are the last ones.
        if let Some(first_new) = tree.nodes.iter().position(|n| n.kv.is_empty()) {
            self.compute_nodes(be, tree, first_new, scratch);
        }
        // Per sequence its (row, next character) pairs, in order.
        let scored: Vec<Vec<(usize, u32)>> = seqs
            .iter()
            .zip(&paths)
            .map(|((q, st), path)| {
                path.iter()
                    .zip(&q[1..])
                    .skip(st - 1)
                    .map(|(&node, &token)| (node, token))
                    .collect()
            })
            .collect();
        self.predict_next(be, tree, &scored, scratch);
        let term = |&(node, token): &(usize, u32)| {
            tree.nodes[node]
                .next
                .iter()
                .find(|(t, _)| *t == token)
                .expect("predicted just above")
                .1
        };
        scored
            .iter()
            .map(|pairs| pairs.iter().map(term).fold(0.0, |ll, t| ll + t))
            .collect()
    }

    /// The rows of the nodes from `first_new` on: the forward pass of `shared_prefix_ll`, every sum in its order.
    fn compute_nodes(
        &self,
        be: Backend,
        tree: &mut RerankTree,
        first_new: usize,
        scratch: &mut Scratch,
    ) {
        let d = self.d;
        let paths: Vec<Vec<usize>> = (first_new..tree.nodes.len())
            .map(|n| tree.path_to(n))
            .collect();
        let rows = paths.len();
        #[cfg(test)]
        ask_counter::ROWS.with(|c| c.set(c.get() + rows));
        let rd = mul_checked(rows, d);
        let x = ensure_len(&mut scratch.x, rd);
        let ln = ensure_len(&mut scratch.ln, rd);
        let proj = ensure_len(&mut scratch.proj, rd);
        let (seg0, rest) = ensure_len(&mut scratch.big, mul_checked(12, rd)).split_at_mut(4 * rd);
        let (fc1, tanh_buf) = rest.split_at_mut(4 * rd);

        for ((node, path), row) in tree.nodes[first_new..]
            .iter_mut()
            .zip(&paths)
            .zip(x.chunks_exact_mut(d))
        {
            node.kv = vec![0.0; mul_checked(self.layers.len(), 2 * d)].into();
            self.emb_row(node.token as usize, row);
            row.iter_mut()
                .zip(&self.pos[(path.len() - 1) * d..][..d])
                .for_each(|(o, p)| *o += p);
        }
        for (li, l) in self.layers.iter().enumerate() {
            let (qkv, att) = seg0.split_at_mut(3 * rd);
            bias_rows_into(&l.qkv_b, rows, qkv);
            layer_norm_into(x, &l.ln1_w, &l.ln1_b, ln);
            self.mul(be, ln, &l.qkv_w, qkv, (rows, d, 3 * d), false);
            for (node, row) in tree.nodes[first_new..]
                .iter_mut()
                .zip(qkv.chunks_exact(3 * d))
            {
                node.kv[2 * li * d..][..2 * d].copy_from_slice(&row[d..]);
            }
            for ((path, row), out) in paths
                .iter()
                .zip(qkv.chunks_exact(3 * d))
                .zip(att.chunks_exact_mut(d))
            {
                let kv: Vec<&[f32]> = path
                    .iter()
                    .map(|&n| &tree.nodes[n].kv[2 * li * d..][..2 * d])
                    .collect();
                self.attend(&row[..d], &kv, out);
            }
            bias_rows_into(&l.proj_b, rows, proj);
            self.mul(be, att, &l.proj_w, proj, (rows, d, d), false);
            x.iter_mut().zip(proj.iter()).for_each(|(a, b)| *a += b);

            bias_rows_into(&l.fc1_b, rows, fc1);
            layer_norm_into(x, &l.ln2_w, &l.ln2_b, ln);
            self.mul(be, ln, &l.fc1_w, fc1, (rows, d, 4 * d), false);
            gelu_into(be, fc1, seg0, tanh_buf);
            bias_rows_into(&l.fc2_b, rows, proj);
            self.mul(be, fc1, &l.fc2_w, proj, (rows, 4 * d, d), false);
            x.iter_mut().zip(proj.iter()).for_each(|(a, b)| *a += b);
        }
        layer_norm_into(x, &self.lnf_w, &self.lnf_b, ln);
        for (node, row) in tree.nodes[first_new..].iter_mut().zip(ln.chunks_exact(d)) {
            node.hidden = row.into();
        }
    }

    /// One row's attention to the rows of its path (`kv`: K then V each), its own last.
    fn attend(&self, q: &[f32], kv: &[&[f32]], out: &mut [f32]) {
        let (d, dh) = (self.d, self.d / self.n_head);
        let scale = (dh as f32).sqrt();
        out.fill(0.0);
        for (hd, (q, o)) in q.chunks_exact(dh).zip(out.chunks_exact_mut(dh)).enumerate() {
            let mut s: Vec<f32> = kv
                .iter()
                .map(|r| {
                    q.iter()
                        .zip(&r[hd * dh..][..dh])
                        .map(|(a, b)| a * b)
                        .sum::<f32>()
                        / scale
                })
                .collect();
            let m = s.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
            s.iter_mut().for_each(|e| *e = (*e - m).exp());
            let sum: f32 = s.iter().sum();
            for (s, r) in s.iter().zip(kv) {
                let w = s / sum;
                o.iter_mut()
                    .zip(&r[d + hd * dh..][..dh])
                    .for_each(|(o, v)| *o += w * v);
            }
        }
    }

    /// Fills `Node::next` for every pair not asked before; one row of logits per node that misses any.
    fn predict_next(
        &self,
        be: Backend,
        tree: &mut RerankTree,
        scored: &[Vec<(usize, u32)>],
        scratch: &mut Scratch,
    ) {
        let mut missing: Vec<(usize, u32)> = scored
            .iter()
            .flatten()
            .copied()
            .filter(|&(node, token)| !tree.nodes[node].next.iter().any(|(t, _)| *t == token))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        let asked: Vec<&[(usize, u32)]> = missing.chunk_by(|a, b| a.0 == b.0).collect();
        if asked.is_empty() {
            return;
        }
        let (d, v) = (self.d, self.v);
        let hidden = ensure_len(&mut scratch.rows, mul_checked(asked.len(), d));
        for (row, pairs) in hidden.chunks_exact_mut(d).zip(&asked) {
            row.copy_from_slice(&tree.nodes[pairs[0].0].hidden);
        }
        let logits = ensure_len(&mut scratch.big, mul_checked(asked.len(), v));
        logits.fill(0.0);
        self.mul_logits(be, hidden, logits, (asked.len(), d, v));
        let mut e = vec![0f32; v];
        for (z, pairs) in logits.chunks_exact_mut(v).zip(&asked) {
            let m = z.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
            z.iter_mut().for_each(|x| *x -= m);
            exp_into(be, z, &mut e);
            let log_sum = e.iter().map(|&x| x as f64).sum::<f64>().ln();
            for &(node, token) in *pairs {
                tree.nodes[node].remember(token, (z[token as usize] as f64 - log_sum) / LN10);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> TinyLm {
        TinyLm::load(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .join("data/lm/tinylm.sjtl"),
        )
        .unwrap()
    }

    fn kept(m: &TinyLm) -> usize {
        m.scratch
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|s| s.tree.as_ref())
            .map_or(0, |t| t.nodes.len())
    }

    fn check(kept: &TinyLm, fresh: &TinyLm, cands: &[&str], key: &str) {
        let bits = |ll: Vec<f64>| ll.into_iter().map(f64::to_bits).collect::<Vec<_>>();
        let want = fresh.rerank_ll_with(Backend::Plain, cands, key).unwrap();
        assert_eq!(
            bits(kept.rerank_ll_kept(Backend::Plain, cands, key).unwrap()),
            bits(want)
        );
    }

    #[test]
    fn typing_deleting_and_changing_context_score_as_a_fresh_call() {
        let (m, fresh) = (model(), model());
        let long = "今天下午我們一起去公園散步然後再去吃晚餐好不好".repeat(8);
        let calls: [(&str, &[&str]); 9] = [
            ("", &["今天", "金田"]),
            ("", &["今天下", "金田下", "今天夏"]),
            ("", &["今天下午", "金田下午", "今天夏午", "今"]),
            ("", &["今天下", "金田夏"]),
            ("昨天", &["今天下午", "", "金田下午"]),
            ("昨天，", &["我們", "我門"]),
            ("昨天", &["今天下午我", "今天下午窩"]),
            (&long, &["公園", "公圓"]),
            (&long, &["公園散步", "公圓散步", "公園三步"]),
        ];
        for (key, cands) in calls {
            check(&m, &fresh, cands, key);
        }
    }

    #[test]
    fn kept_rows_stay_bounded() {
        let (m, fresh) = (model(), model());
        let text = "今天下午我們一起去公園散步";
        for from in 0..7 {
            let key: String = text.chars().skip(from).collect();
            check(&m, &fresh, &["好", "號"], &key);
            assert!(kept(&m) <= KEEP_CALLS as usize * (1 + text.chars().count()));
        }
    }

    #[test]
    fn a_call_makes_room_before_it_computes() {
        let node = |tree: &mut RerankTree, call: u64, tokens: &[u32]| {
            tree.call = call;
            let mut paths = vec![tree.walk(tokens)];
            tree.drop_old(&mut paths);
            paths.remove(0)
        };
        let mut tree = RerankTree::new(0);
        let old: Vec<u32> = (0..100).collect();
        assert_eq!(node(&mut tree, 1, &old).len(), 100);
        // 3 shared + 37 new are more than fit beside the old ones: gone before any row is computed, and the paths follow the moved nodes.
        let new: Vec<u32> = (0..3).chain(200..237).collect();
        let path = node(&mut tree, 2, &new);
        assert_eq!(tree.nodes.len(), 40);
        let read: Vec<u32> = path.iter().map(|&n| tree.nodes[n].token).collect();
        assert_eq!(read, new);
        assert_eq!(tree.path_to(path[39]), path);
    }

    #[test]
    fn a_call_above_the_limit_scores_the_same_and_keeps_only_the_limit() {
        let (m, fresh) = (model(), model());
        let text = "今天下午我們一起去公園散步然後再去吃晚餐";
        // No shared first character, so every candidate is a path of its own.
        let cands: Vec<String> = "一二三四五六七八"
            .chars()
            .map(|c| format!("{c}{text}"))
            .collect();
        let cands: Vec<&str> = cands.iter().map(String::as_str).collect();
        for _ in 0..2 {
            check(&m, &fresh, &cands, "");
            assert_eq!(kept(&m), MAX_NODES);
        }
    }

    #[test]
    fn a_wiped_node_holds_nothing_of_the_text() {
        let mut n = Node {
            parent: ROOT,
            token: 7,
            last_call: 1,
            kv: vec![1.0; 8].into(),
            hidden: vec![1.0; 4].into(),
            next: Vec::new(),
        };
        let asked: Vec<(u32, f64)> = (1..=9).map(|t| (t, -f64::from(t))).collect();
        asked.iter().for_each(|&(t, p)| n.remember(t, p));
        assert_eq!(n.next, asked, "growing by hand loses nothing");
        n.wipe();
        assert_eq!(n.token, 0);
        assert!(n.kv.iter().chain(n.hidden.iter()).all(|&x| x == 0.0));
        assert!(n.next.iter().all(|&e| e == (0, 0.0)));
    }

    #[test]
    fn overlapping_clears_forget_rows_written_after_the_first_epoch_change() {
        let m = TinyLm::parse(include_bytes!("../../../eval/golden/tinylm-tiny/tiny-int8-v7.sjtl")).unwrap();
        assert!(m.use_eos());
        // A clear advanced the epoch but has not locked the slot yet. Another engine sharing the model scores in that epoch.
        m.tree_epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        m.rerank_ll_kept(Backend::Plain, &["一", "丁"], "").unwrap();
        assert!(kept(&m) > 0);
        // While the first clear holds the slot, the second clear advances the epoch and its try_lock fails.
        forget_pred_in_with_hook(&m.scratch, &m.tree_epoch, || m.forget_pred_prefix());
        assert_eq!(kept(&m), 0, "the second clear must leave no tokens in the idle slot");
    }

    #[test]
    fn the_tree_goes_with_the_left_text_and_with_trimmed_memory() {
        let m = std::sync::Arc::new(model());
        let score = || {
            m.rerank_ll_kept(Backend::Plain, &["今天", "金田"], "昨天")
                .unwrap()
        };
        let first = score();
        assert!(kept(&m) > 0);
        m.forget_pred_prefix();
        assert_eq!(kept(&m), 0);
        // A job made before the text was cleared may still run after it: nothing of it stays.
        let stale = RerankPending::new(&m);
        m.forget_pred_prefix();
        assert_eq!(score(), first);
        stale.ran();
        assert_eq!(kept(&m), 0);
        // The same when it runs again (the C ABI allows it).
        score();
        stale.ran();
        assert_eq!(kept(&m), 0);
        // Freeing it later, or a job that never ran, leaves the next composition's rows alone.
        let unrun = RerankPending::new(&m);
        m.forget_pred_prefix();
        score();
        let rows = kept(&m);
        drop((stale, unrun));
        assert_eq!(kept(&m), rows);
        // Cleared while a job holds the scratch: forgotten when the job returns it.
        score();
        let loan = m.borrow_scratch();
        m.forget_pred_prefix();
        drop(loan);
        assert_eq!(kept(&m), 0);
        score();
        m.trim_memory();
        assert_eq!(kept(&m), 0);
    }

    #[test]
    fn concurrent_clear_between_borrow_and_epoch_check_retains_no_nodes() {
        let (m, fresh) = (model(), model());
        let bits = |ll: Vec<f64>| ll.into_iter().map(f64::to_bits).collect::<Vec<_>>();
        m.rerank_ll_kept(Backend::Plain, &["今天", "金田"], "昨天")
            .unwrap();
        assert!(kept(&m) > 0);
        // Clear runs after `borrow_scratch()` holds the slot and before the epoch check inside the lock.
        let got = m
            .rerank_ll_kept_with_hook(Backend::Plain, &["明天", "明田"], "昨天", m.use_eos, None, || {
                m.forget_pred_prefix()
            })
            .unwrap();
        let want = fresh
            .rerank_ll_with(Backend::Plain, &["明天", "明田"], "昨天")
            .unwrap();
        assert_eq!(bits(got), bits(want));
        assert_eq!(
            kept(&m),
            0,
            "direct rerank must not retain rows when cleared after borrowing scratch"
        );
    }

    #[test]
    fn stale_planned_job_never_writes_rows_to_shared_scratch() {
        let (m, fresh) = (std::sync::Arc::new(model()), model());
        let bits = |ll: Vec<f64>| ll.into_iter().map(f64::to_bits).collect::<Vec<_>>();
        let stale = RerankPending::new(&m);
        m.forget_pred_prefix();
        let got = m
            .rerank_ll_kept_at(
                Backend::Plain,
                &["今天", "金田"],
                "昨天",
                m.use_eos,
                Some(stale.epoch()),
            )
            .unwrap();
        let want = fresh
            .rerank_ll_with(Backend::Plain, &["今天", "金田"], "昨天")
            .unwrap();
        assert_eq!(bits(got), bits(want));
        assert_eq!(
            kept(&m),
            0,
            "stale planned job must wipe its temporary tree before releasing scratch, even before ran()"
        );
        // Even if a fresh caller populated the new epoch's tree, the stale job must not append its rows into it.
        m.rerank_ll_kept(Backend::Plain, &["公園", "公圓"], "下午")
            .unwrap();
        let fresh_rows = kept(&m);
        assert!(fresh_rows > 0);
        m.rerank_ll_kept_at(
            Backend::Plain,
            &["今天", "金田"],
            "昨天",
            m.use_eos,
            Some(stale.epoch()),
        )
        .unwrap();
        assert_eq!(
            kept(&m),
            fresh_rows,
            "stale planned job must leave the current epoch's shared tree untouched before ran()"
        );
        stale.ran();
        assert_eq!(kept(&m), 0);
    }

    #[test]
    fn concurrent_clear_during_tokenization_retains_no_nodes() {
        let (m, fresh) = (model(), model());
        let bits = |ll: Vec<f64>| ll.into_iter().map(f64::to_bits).collect::<Vec<_>>();
        m.rerank_ll_kept(Backend::Plain, &["今天", "金田"], "昨天")
            .unwrap();
        assert!(kept(&m) > 0);
        // Clear completes after entry epoch snapshot and during tokenization, before `borrow_scratch()`.
        let got = m
            .rerank_ll_kept_with_hooks(
                Backend::Plain,
                &["明天", "明田"],
                "昨天",
                m.use_eos,
                None,
                || m.forget_pred_prefix(),
                || {},
            )
            .unwrap();
        let want = fresh
            .rerank_ll_with(Backend::Plain, &["明天", "明田"], "昨天")
            .unwrap();
        assert_eq!(bits(got), bits(want));
        assert_eq!(
            kept(&m),
            0,
            "direct rerank must not retain rows when cleared during tokenization"
        );
    }

    #[test]
    fn mixed_append_eos_true_and_false_share_tree_bit_for_bit() {
        let m = TinyLm::parse(include_bytes!("../../../eval/golden/tinylm-tiny/tiny-int8-v7.sjtl")).unwrap();
        let fresh = TinyLm::parse(include_bytes!("../../../eval/golden/tinylm-tiny/tiny-int8-v7.sjtl")).unwrap();
        assert!(m.use_eos());
        let bits = |ll: Vec<f64>| ll.into_iter().map(f64::to_bits).collect::<Vec<_>>();
        for (append_eos, cands, key) in [
            (false, &["一", "丁"][..], ""),
            (true, &["一", "丁"][..], ""),
            (false, &["一丁", "丁一"][..], ""),
            (true, &["一丁", "丁一"][..], ""),
            (false, &["一", "丁"][..], "一"),
            (true, &["一", "丁"][..], "一"),
        ] {
            let got = m
                .rerank_ll_kept_at(Backend::Plain, cands, key, append_eos, None)
                .unwrap();
            let want = fresh
                .rerank_ll_with_hook_eos(Backend::Plain, cands, key, append_eos, || {})
                .unwrap();
            assert_eq!(bits(got), bits(want), "append_eos={append_eos} key={key:?}");
        }
    }

    #[test]
    fn non_tree_borrower_wipes_stale_tree_on_acquire() {
        let m = model();
        m.rerank_ll_kept(Backend::Plain, &["今天", "金田"], "昨天")
            .unwrap();
        assert!(kept(&m) > 0);
        // Simulate a clear that bumped `tree_epoch` while the slot was held (so `try_lock` missed).
        m.tree_epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // A subsequent non-tree borrower (e.g. `ll_many`) acquires `scratch` via `borrow_scratch()`.
        let mut loan = m.borrow_scratch();
        let nodes_while_held = loan
            .as_mut()
            .tree
            .as_ref()
            .map_or(0, |t| t.nodes.len());
        assert_eq!(
            nodes_while_held, 0,
            "stale rerank tree must be wiped immediately upon scratch acquire, not deferred until return"
        );
    }
}
