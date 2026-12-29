//! The reading table as it was built before LOAD-HEAP-1 (a box for every reading, word and key, a list for every character), kept as the reference the flat
//! build is compared with, value by value.
use super::*;

/// The no-count score of a lexicon: the score most single-character (reading, char) pairs share (ties: the larger bit pattern, a fixed choice).
fn no_count_score(by_char: &HashMap<char, Vec<(u32, f64)>>) -> Option<f64> {
    let mut pairs: HashMap<u64, usize> = HashMap::new();
    for &(_, s) in by_char.values().flatten() {
        *pairs.entry(s.to_bits()).or_default() += 1;
    }
    pairs.iter().max_by_key(|&(&bits, &n)| (n, bits)).map(|(&bits, _)| f64::from_bits(bits))
}

/// The mc table of a lexicon (the research's `floor_mc` over `mc_logp`), for the uncounted single-character floor pairs (`is_floor_pair`), plus
/// the lexicon's `no_count` mode score: M(r, w) = 10^s(r, w) + the mass 10^s of every multi-character word of `base` (the text of
/// `bopomola-data.txt` alone, the same rows `Lexicon::parse_with` reads), once per position whose character is w and whose syllable is r;
/// the value is `log10 M(r, w)` minus the largest over w's readings in `lex` (not capped). A (reading, word) that repeats in `base`
/// counts once, at its largest score; the masses add up in the order the pairs first occur in the file, which is the order the research sums in.
/// Keyed by (syllable id, character).
fn build_floor_mc(lex: &Lexicon, base: impl BufRead) -> std::io::Result<(HashMap<(u32, char), f64>, Option<f64>)> {
    // The single-character rows of one-syllable readings, per character (largest score over duplicate rows).
    let lv = lex.startup_view();
    let mut by_char: HashMap<char, Vec<(u32, f64)>> = HashMap::new();
    for (syl, range) in lv.single_readings() {
        for p in range {
            let (w, score) = lv.entry(p);
            let mut cs = w.chars();
            if let (Some(c), None) = (cs.next(), cs.next()) {
                let v = by_char.entry(c).or_default();
                match v.iter_mut().find(|(s, _)| *s == syl) {
                    Some(e) => e.1 = e.1.max(score),
                    None => v.push((syl, score)),
                }
            }
        }
    }
    drop(lv);
    let no_count = no_count_score(&by_char);
    by_char.retain(|_, v| {
        let best = v.iter().map(|&(_, s)| s).fold(f64::NEG_INFINITY, f64::max);
        v.iter().any(|&(_, s)| is_floor_pair(s, best, no_count))
    });
    if by_char.is_empty() {
        // Nothing to count, but the whole file is still read: text that is not UTF-8 is an error here as it is anywhere else.
        for_each_line(base, |_| {})?;
        return Ok((HashMap::new(), no_count));
    }
    let rows = multi_rows_reader(base, |c| by_char.contains_key(&c))?;
    // Per (syllable, character): the plain sum of 10^score in file order, and the same sum kept shifted by its largest score (largest, shifted).
    let none = (0.0, f64::NEG_INFINITY, 0.0);
    let mut extra: HashMap<(u32, char), (f64, f64, f64)> = HashMap::new();
    for (reading, word, score) in rows {
        for (c, syl) in word.chars().zip(reading.split('-')) {
            if let (true, Some(id)) = (by_char.contains_key(&c), lex.syl_id(syl)) {
                let (plain, top, shifted) = extra.entry((id, c)).or_insert(none);
                *plain += 10f64.powf(score);
                if score > *top {
                    *shifted = *shifted * 10f64.powf(*top - score) + 1.0;
                    *top = score;
                } else {
                    *shifted += 10f64.powf(score - *top);
                }
            }
        }
    }
    // log10 M(r, w): the plain sum; only when every 10^s underflows (scores below about -308) the shifted one, so the value stays finite and the
    // table `dump_table` writes still loads.
    let log_mass = |s: f64, (plain, top, shifted): (f64, f64, f64)| {
        let m = (10f64.powf(s) + plain).log10();
        if m.is_finite() {
            return m;
        }
        let t = top.max(s);
        t + (shifted * 10f64.powf(top - t) + 10f64.powf(s - t)).log10()
    };
    let mut out = HashMap::new();
    for (c, readings) in &by_char {
        let best_lex = readings.iter().map(|&(_, s)| s).fold(f64::NEG_INFINITY, f64::max);
        let m: Vec<f64> = readings.iter().map(|&(syl, s)| log_mass(s, extra.get(&(syl, *c)).copied().unwrap_or(none))).collect();
        let best = m.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        for (&(syl, s), m) in readings.iter().zip(&m) {
            if is_floor_pair(s, best_lex, no_count) {
                // Saturates only where two finite extremes (about ±1e308) overflow to -inf; every finite difference is kept as is.
                out.insert((syl, *c), (m - best).max(f64::MIN));
            }
        }
    }
    Ok((out, no_count))
}

/// The multi-character rows of `base` (the text of `bopomola-data.txt`, read line by line) with at least one character `keep` accepts, one per
/// (reading, word) at its largest score, in first-occurrence order (the rows `Lexicon::parse_with` reads). The callers sum only over the
/// characters they keep, so a row without one adds nothing; leaving it out keeps the load's transient memory to the few rows that count.
/// Sharding the lookup map (16 shards) and chunking the output rows (2048/chunk) keeps every transient allocation well below macOS's 2 MiB
/// `Malloc Large` threshold while preserving exact first-occurrence order and `f64::max` semantics.
fn multi_rows_reader(base: impl BufRead, keep: impl Fn(char) -> bool) -> std::io::Result<impl Iterator<Item = (Box<str>, Box<str>, f64)>> {
    const SHARDS: usize = 16;
    const CHUNK: usize = 2048;
    let mut at: [HashMap<Box<str>, usize>; SHARDS] = std::array::from_fn(|_| HashMap::new());
    let mut chunks: Vec<Vec<(Box<str>, Box<str>, f64)>> = Vec::new();
    let mut count = 0usize;
    let mut key_buf = String::new();
    for_each_line(base, |l| {
        if l.starts_with(['#', '_']) {
            return;
        }
        let mut it = l.split_whitespace();
        let (Some(reading), Some(word), Some(score), None) = (it.next(), it.next(), it.next(), it.next()) else { return };
        let n = word.chars().count();
        if n < 2 || n != reading.split('-').count() || !word.chars().any(&keep) {
            return;
        }
        let Ok(score) = score.parse::<f64>() else { return };
        // `reading` and `word` come from `split_whitespace`, so neither can contain `'\t'`.
        key_buf.clear();
        key_buf.push_str(reading);
        key_buf.push('\t');
        key_buf.push_str(word);
        let h = key_buf.bytes().fold(0x811c_9dc5u32, |a, b| (a ^ b as u32).wrapping_mul(0x0100_0193));
        let shard = &mut at[(h as usize) & (SHARDS - 1)];
        match shard.get(key_buf.as_str()) {
            Some(&idx) => {
                let row = &mut chunks[idx / CHUNK][idx % CHUNK];
                row.2 = row.2.max(score);
            }
            None => {
                if chunks.last().is_none_or(|c| c.len() == CHUNK) {
                    chunks.push(Vec::with_capacity(CHUNK));
                }
                chunks.last_mut().unwrap().push((Box::from(reading), Box::from(word), score));
                shard.insert(Box::from(key_buf.as_str()), count);
                count += 1;
            }
        }
    })?;
    Ok(chunks.into_iter().flatten())
}

fn with_mass(mut me: ReadingDecode, lex: &Lexicon, base: impl BufRead) -> std::io::Result<ReadingDecode> {
    // The single-character readings per character (syllable ids, first occurrence first).
    let lv = lex.startup_view();
    let mut by_char: HashMap<char, Vec<u32>> = HashMap::new();
    for (syl, range) in lv.single_readings() {
        for p in range {
            let w = lv.entry(p).0;
            let mut cs = w.chars();
            if let (Some(c), None) = (cs.next(), cs.next()) {
                let v = by_char.entry(c).or_default();
                if !v.contains(&syl) {
                    v.push(syl);
                }
            }
        }
    }
    let body = |syl: u32| lex.syl_names()[syl as usize].chars().filter(|c| !TONE_MARKS.contains(c)).collect::<String>();
    by_char.retain(|c, v| {
        let c = c.to_string();
        v.len() >= 2
            && v.iter().all(|&s| me.logp_view(&lv, &lex.syl_names()[s as usize], &c) == Some(0.0))
            && v.iter().map(|&s| body(s)).collect::<HashSet<_>>().len() >= 2
    });
    drop(lv);
    let mut m: HashMap<(u32, char), f64> = HashMap::new();
    for (reading, word, score) in multi_rows_reader(base, |c| by_char.contains_key(&c))? {
        for (c, syl) in word.chars().zip(reading.split('-')) {
            if let (true, Some(id)) = (by_char.contains_key(&c), lex.syl_id(syl)) {
                if by_char[&c].contains(&id) {
                    *m.entry((id, c)).or_insert(0.0) += 10f64.powf(score);
                }
            }
        }
    }
    for (c, readings) in &by_char {
        let mx = readings.iter().map(|&s| m.get(&(s, *c)).copied().unwrap_or(0.0)).fold(0.0, f64::max);
        if mx == 0.0 {
            continue;
        }
        for &s in readings {
            // A mass that overflows to inf (a score above about 308): inf/inf is the largest mass itself, so t = 0 (not NaN); x/inf saturates
            // like the other t sources instead of giving -inf.
            let ratio = (m.get(&(s, *c)).copied().unwrap_or(0.0) + MASS_EPS) / (mx + MASS_EPS);
            let t = if ratio.is_nan() { 0.0 } else { ratio.log10().max(f64::MIN) };
            let syl = lex.syl_names()[s as usize].as_str();
            let exempt = SANDHI.contains(&(syl, c.to_string().as_str())) || me.exempt.contains(&(syl.to_string(), *c));
            if mass_adopts(t) && !exempt {
                me.mass.insert((s, *c), t);
            }
        }
    }
    me.mass_built = true;
    Ok(me)
}

/// The table of `engine::load_reading_decode`, built the old way from the text of `bopomola-data.txt` and of the exemption list.
pub(super) fn built(lex: &Lexicon, base: &str, exempt: &str) -> ReadingDecode {
    let (floor_mc, no_count) = build_floor_mc(lex, base.as_bytes()).unwrap();
    let rd = ReadingDecode { floor_mc, no_count, exempt: HashSet::new(), exempt_sha8: String::new(), mass: HashMap::new(), mass_built: false, norm: HashMap::new(), norm_built: false, table: None, from_file: false };
    with_mass(rd.with_exempt(exempt).unwrap(), lex, base.as_bytes()).unwrap().with_syllable_norm(lex)
}
