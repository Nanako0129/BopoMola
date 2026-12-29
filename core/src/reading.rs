//! Reading decode (docs/spec/decoder.md §5): the n-gram decoder adds a
//! reading term to the path score of every single-character word, `LAMBDA * max(t(r, w), -CAP)`, t being P5's reading term
//! (the reading-channel research's `lex_logp`) with the sandhi exemption and the `floor_mc` floor and the 16 pairs of
//! `data/lexicon/std-exempt.tsv` (R1g, and the only-reading pairs of tools/std_exempt.py's second rule), the registered arm B-f of section R1c. The table is built by `engine::load_reading_decode` from the merged
//! lexicon and the data directory, and handed to the decoder by `CappedLexicon::with_reading`; the engine (`load_lm`), the evaluation CLI and the replay
//! all call that one function. A lexicon built without it decodes as before. Last of all `with_mass` (reading-counts B, variant T3b) lets the
//! multi-character words tell apart the readings of a character whose single-character scores tie.
use crate::Lexicon;
use crate::eval::sha256_hex;
use std::collections::{HashMap, HashSet};
use std::io::BufRead;

#[cfg(test)]
mod oracle;

/// Weight of the reading term in the path score (R1 README, R1c: lambda 2.0 of the registered grid, arm B-f; R1d fixes it, no selection).
pub const LAMBDA: f64 = 2.0;
/// Clip of one single-character word's term: at least -CAP (R1 README: c 4, the clip of P5's cell `lex,1.0,4`).
pub const CAP: f64 = 4.0;
/// The score `data/lexicon/bopomola-data.txt` gives a single character's secondary reading it has no count for (the reading-decode research's `LEX_FLOOR`).
/// A pair at this score (or at the lexicon's `no_count` mode score below `LEX_FLOOR` when the character has a counted reading) is estimated from the
/// multi-character words instead (`ReadingDecode::new`); the value is not capped there (only the term's `CAP` clips it).
pub const LEX_FLOOR: f64 = -6.8;
/// The English-or-Zhuyin comparison reads a floor pair's `floor_mc` value clipped at `-AUTO_FLOOR_CAP` (`term_for_auto`; docs/spec/english-mixed.md
/// §16.3). The comparison's cell (theta, kappa, kappa_dup, §16.4) was chosen while every floor value was capped at 1.5; the cap went for the decoder's
/// choices (contract floor-mc uncap), and without a new grid the comparison keeps reading the old scale. Without it `o s 3` and `o s 4` (reversed
/// ㄋㄟˇ, ㄋㄟˋ, whose most likely word 那 or 哪 reads them at `LEX_FLOOR`) became the English `os` (OS-REV-1).
pub const AUTO_FLOOR_CAP: f64 = 1.5;
/// The tone-sandhi readings that cost nothing (the research's `SANDHI`): 一 read ㄧˊ or ㄧˋ and 不 read ㄅㄨˊ are the standard readings before the
/// right tones (docs/spec/decoder.md §8.1), not rare ones. Whatever the next syllable: the rule that picks the sandhi tone is not checked.
pub const SANDHI: [(&str, &str); 3] = [("ㄧˊ", "一"), ("ㄧˋ", "一"), ("ㄅㄨˊ", "不")];
/// `with_mass` adopts a mass-estimated t only when it is at most `-MASS_MIN_DEDUCTION` (variant T3b of the reading-counts B research; a smaller
/// deduction is a tie the multi-character words do not settle, so the reading stays at 0).
pub const MASS_MIN_DEDUCTION: f64 = 1.0;
/// Added to both masses of the ratio in `with_mass`, so a reading no multi-character word reads gets a finite (very negative) t.
const MASS_EPS: f64 = 1e-9;
/// The tone marks and the neutral-tone dot: a syllable without them is its initial and final.
const TONE_MARKS: [char; 4] = ['ˊ', 'ˇ', 'ˋ', '˙'];

/// Whether `with_mass` adopts the mass-estimated `t`: a deduction of at least `MASS_MIN_DEDUCTION`, the boundary included.
fn mass_adopts(t: f64) -> bool {
    t <= -MASS_MIN_DEDUCTION
}

fn is_floor(score: f64) -> bool {
    (score - LEX_FLOOR).abs() < 1e-9
}

/// The no-count score of a lexicon: the score most single-character (reading, char) pairs share (ties: the larger bit pattern, a fixed choice).
fn no_count_score(by_char: &ByChar) -> Option<f64> {
    let mut pairs: HashMap<u64, usize> = HashMap::new();
    for &(_, _, s) in &by_char.list {
        *pairs.entry(s.to_bits()).or_default() += 1;
    }
    pairs.iter().max_by_key(|&(&bits, &n)| (n, bits)).map(|(&bits, _)| f64::from_bits(bits))
}

/// Whether a single-character pair at `score` (for a character whose largest single-character score is `best`) has no corpus reading count and
/// should be estimated from multi-character words (`build_floor_mc`): either at `LEX_FLOOR` (-6.8), or at the lexicon's `no_count` mode score
/// (only when that mode sits below `LEX_FLOOR` and the character has another reading counted above it; characters whose every reading sits at
/// `no_count` stay tied at 0 for `with_mass`).
fn is_floor_pair(score: f64, best: f64, no_count: Option<f64>) -> bool {
    if is_floor(score) {
        return true;
    }
    no_count.is_some_and(|nc| nc < LEX_FLOOR - 1e-9 && (score - nc).abs() < 1e-9 && best > nc + 1e-9)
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
    let mut by_char = ByChar::new(&lv);
    drop(lv);
    let no_count = no_count_score(&by_char);
    by_char.retain(|_, v| {
        let best = v.iter().map(|x| x.2).fold(f64::NEG_INFINITY, f64::max);
        v.iter().any(|x| is_floor_pair(x.2, best, no_count))
    });
    if by_char.at.is_empty() {
        // Nothing to count, but the whole file is still read: text that is not UTF-8 is an error here as it is anywhere else.
        for_each_line(base, |_| {})?;
        return Ok((HashMap::new(), no_count));
    }
    let rows = MultiRows::read(base, |c| by_char.has(c), MultiRows::FLOOR_ROWS)?;
    // Per (syllable, character): the plain sum of 10^score in file order, and the same sum kept shifted by its largest score (largest, shifted).
    let none = (0.0, f64::NEG_INFINITY, 0.0);
    let mut extra: HashMap<(u32, char), (f64, f64, f64)> = HashMap::new();
    for (reading, word, score) in rows.iter() {
        for (c, syl) in word.chars().zip(reading.split('-')) {
            if let (true, Some(id)) = (by_char.has(c), lex.syl_id(syl)) {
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
    for (c, readings) in by_char.iter() {
        let best_lex = readings.iter().map(|x| x.2).fold(f64::NEG_INFINITY, f64::max);
        let m: Vec<f64> = readings.iter().map(|&(_, syl, s)| log_mass(s, extra.get(&(syl, c)).copied().unwrap_or(none))).collect();
        let best = m.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        for (&(_, syl, s), m) in readings.iter().zip(&m) {
            if is_floor_pair(s, best_lex, no_count) {
                // Saturates only where two finite extremes (about ±1e308) overflow to -inf; every finite difference is kept as is.
                out.insert((syl, c), (m - best).max(f64::MIN));
            }
        }
    }
    Ok((out, no_count))
}

/// The lines of `r` (line ends `\n` or `\r\n` removed, like `str::lines`), one line buffer reused; a read error, text that is not UTF-8 included, ends it.
pub(crate) fn for_each_line(mut r: impl BufRead, mut on_line: impl FnMut(&str)) -> std::io::Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            return Ok(());
        }
        if line.ends_with('\n') {
            line.pop();
            if line.ends_with('\r') {
                line.pop();
            }
        }
        on_line(&line);
    }
}

/// A list in a buffer of its own (`AnonBuf`), twice as big when it is full. On macOS, iOS and Linux that is a mapping, which goes back to the system when
/// the list is dropped, whatever the allocator does with freed blocks.
struct Flat<T: crate::mmap::Zeroable> {
    buf: crate::mmap::AnonBuf<T>,
    len: usize,
}

impl<T: crate::mmap::Zeroable> Flat<T> {
    fn new(cap: usize) -> Flat<T> {
        Flat { buf: crate::mmap::AnonBuf::try_new_zeroed(cap).expect("memory for the reading table"), len: 0 }
    }

    /// An empty list that holds at least `cap`, to replace one that is full.
    fn bigger(cap: usize) -> Flat<T> {
        #[cfg(test)]
        GROWN.with(|g| g.set(g.get() + 1));
        Flat::new(cap.next_power_of_two())
    }

    fn push_all(&mut self, more: &[T]) {
        let end = self.len + more.len();
        if end > self.buf.len() {
            let mut big = Flat::bigger(end);
            big.buf[..self.len].copy_from_slice(&self.buf[..self.len]);
            self.buf = big.buf;
        }
        self.buf[self.len..end].copy_from_slice(more);
        self.len = end;
    }
}

#[cfg(test)]
thread_local! {
    /// How often a list of this thread was full.
    static GROWN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The multi-character rows of `bopomola-data.txt` with at least one character `keep` accepts, one per (reading, word) at its largest score, in
/// first-occurrence order (the rows `Lexicon::parse_with` reads). The callers sum only over the characters they keep, so a row without one adds nothing;
/// leaving it out keeps the load's transient memory to the rows that count. Flat lists, not a box a reading, word and key: tens of thousands of small
/// blocks that live together and die together leave their pages in the process after the load (contract load-heap-1).
struct MultiRows {
    /// Every row's reading and word, one after the other.
    text: Flat<u8>,
    /// Three numbers a row: where its text starts, the bytes of the reading, the bytes of the word.
    at: Flat<u32>,
    score: Flat<f64>,
}

impl MultiRows {
    /// Rows `build_floor_mc` and `with_mass_from_reader` make room for on the shipped S13 file (so neither grows at load).
    /// Where a buffer is no mapping (Windows) all of it is filled with zeros, so each asks for what it needs.
    const FLOOR_ROWS: usize = 1 << 19;
    const MASS_ROWS: usize = 1 << 16;

    /// `rows` (a power of two): how many rows the lists hold before they grow, at 40 bytes a row (35 in the shipped file).
    fn read(base: impl BufRead, keep: impl Fn(char) -> bool, rows: usize) -> std::io::Result<MultiRows> {
        let mut me = MultiRows { text: Flat::new(40 * rows), at: Flat::new(3 * rows), score: Flat::new(rows) };
        // Open addressing over the row numbers plus one (0: free), at most half full.
        let mut slots: Flat<u32> = Flat::new(2 * rows);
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
            let (reading, word) = (reading.as_bytes(), word.as_bytes());
            match me.slot(&slots.buf, reading, word) {
                (_, Some(row)) => me.score.buf[row] = me.score.buf[row].max(score),
                (free, None) => {
                    let start = u32::try_from(me.text.len).expect("a word list below 4 GiB");
                    me.at.push_all(&[start, reading.len() as u32, word.len() as u32]);
                    me.text.push_all(reading);
                    me.text.push_all(word);
                    me.score.push_all(&[score]);
                    slots.buf[free] = me.score.len as u32;
                    if 2 * me.score.len >= slots.buf.len() {
                        slots = Flat::bigger(2 * slots.buf.len());
                        for row in 0..me.score.len {
                            let (reading, word) = me.bytes(row);
                            let (free, _) = me.slot(&slots.buf, reading, word);
                            slots.buf[free] = row as u32 + 1;
                        }
                    }
                }
            }
        })?;
        Ok(me)
    }

    /// Where (reading, word) is in `slots`: its row, or the free slot it would take.
    fn slot(&self, slots: &[u32], reading: &[u8], word: &[u8]) -> (usize, Option<usize>) {
        // FNV-1a; the tab keeps the border between the two, which neither can hold.
        let h = reading.iter().chain(b"\t").chain(word).fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        let mask = slots.len() - 1;
        let mut i = (h ^ (h >> 32)) as usize & mask;
        while slots[i] != 0 {
            let row = slots[i] as usize - 1;
            if self.bytes(row) == (reading, word) {
                return (i, Some(row));
            }
            i = (i + 1) & mask;
        }
        (i, None)
    }

    fn bytes(&self, row: usize) -> (&[u8], &[u8]) {
        let [start, reading, word] = [0, 1, 2].map(|k| self.at.buf[3 * row + k] as usize);
        self.text.buf[start..start + reading + word].split_at(reading)
    }

    /// (reading, word, score), in the order the pairs first occur.
    fn iter(&self) -> impl Iterator<Item = (&str, &str, f64)> {
        let text = |b| std::str::from_utf8(b).expect("copied from a str");
        (0..self.score.len).map(move |row| {
            let (reading, word) = self.bytes(row);
            (text(reading), text(word), self.score.buf[row])
        })
    }
}

/// The single-character entries of the one-syllable readings, by character, in one list.
struct ByChar {
    /// (character, syllable id, largest score over duplicate rows); a character's entries stand together, in the readings' order.
    list: Vec<(char, u32, f64)>,
    /// Where each character's entries are in `list`.
    at: HashMap<char, std::ops::Range<usize>>,
}

impl ByChar {
    fn new(lv: &crate::LexStartupView<'_>) -> ByChar {
        let readings = lv.single_readings();
        let mut list: Vec<(char, u32, f64)> = Vec::with_capacity(readings.iter().map(|r| r.1.len()).sum());
        for (syl, range) in readings {
            for p in range {
                let (w, score) = lv.entry(p);
                let mut cs = w.chars();
                if let (Some(c), None) = (cs.next(), cs.next()) {
                    list.push((c, syl, score));
                }
            }
        }
        list.sort_by_key(|e| e.0); // stable: the readings' order stays
        // Moved down in place, a repeated (character, syllable) into its first entry.
        let mut at: HashMap<char, std::ops::Range<usize>> = HashMap::new();
        let mut n = 0;
        for i in 0..list.len() {
            let (c, syl, score) = list[i];
            let r = at.entry(c).or_insert(n..n);
            match list[r.clone()].iter_mut().find(|e| e.1 == syl) {
                Some(e) => e.2 = e.2.max(score),
                None => {
                    list[n] = (c, syl, score);
                    n += 1;
                    r.end = n;
                }
            }
        }
        list.truncate(n);
        ByChar { list, at }
    }

    fn has(&self, c: char) -> bool {
        self.at.contains_key(&c)
    }

    fn retain(&mut self, mut keep: impl FnMut(char, &[(char, u32, f64)]) -> bool) {
        let list = &self.list;
        self.at.retain(|&c, r| keep(c, &list[r.clone()]));
    }

    fn iter(&self) -> impl Iterator<Item = (char, &[(char, u32, f64)])> {
        self.at.iter().map(|(&c, r)| (c, &self.list[r.clone()]))
    }
}

/// The pairs of an exemption list (`ReadingDecode::with_exempt`); `Err` names the first bad line. `Engine::new_shared` calls it alone when it
/// reuses a built table, so a list that went bad since the table was built still fails the load.
pub(crate) fn parse_exempt(text: &str) -> Result<HashSet<(String, char)>, String> {
    let mut exempt = HashSet::new();
    for (i, l) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty() && !l.starts_with('#')) {
        let mut f = l.split('\t');
        let (Some(syl), Some(w), None) = (f.next(), f.next(), f.next()) else { return Err(format!("line {}: expected syllable<TAB>character", i + 1)) };
        let mut cs = w.chars();
        match (cs.next(), cs.next()) {
            (Some(c), None) if !syl.is_empty() => exempt.insert((syl.to_string(), c)),
            _ => return Err(format!("line {}: expected syllable<TAB>character", i + 1)),
        };
    }
    Ok(exempt)
}

/// What the decoder needs for the reading term besides the lexicon: the mc values of the floor pairs. Built once from the lexicon and the text of
/// `bopomola-data.txt`, read-only afterwards.
pub struct ReadingDecode {
    floor_mc: HashMap<(u32, char), f64>,
    /// The lexicon's no-count mode score (computed once in `build_floor_mc` and reused by `logp_with` and `with_syllable_norm`).
    no_count: Option<f64>,
    /// (syllable, character) pairs whose term is 0 like a `SANDHI` reading (R1g, `std-exempt.tsv`); empty until `with_exempt`.
    exempt: HashSet<(String, char)>,
    /// First 8 hex of the SHA-256 of the exempt list's text (`with_exempt`), for the summary tag; empty until then.
    exempt_sha8: String,
    /// The mass-estimated t of the pairs `with_mass` adopted (each <= `-MASS_MIN_DEDUCTION`); empty until then. Keyed by (syllable id, character).
    mass: HashMap<(u32, char), f64>,
    /// Whether `with_mass` ran, for the summary tag.
    mass_built: bool,
    /// The syllable normalisation (`with_syllable_norm`): per syllable id, k = the largest t among the syllable's counted single characters, for the
    /// syllables where that k is below 0; `logp` then answers `min(0, t - k)` for every single character of the syllable. Empty until then.
    norm: HashMap<u32, f64>,
    /// Whether `with_syllable_norm` ran, for the summary tag.
    norm_built: bool,
    /// Evaluation only (`with_table`, the CLI's `--reading-table`): replaces the whole of `logp` for the pairs of the lexicon; a pair the table lacks
    /// is 0. Keyed by (syllable id, character). `None` in the engine and in every shipping path.
    table: Option<HashMap<(u32, char), f64>>,
    /// Whether the table came from `load-derived.sjld` (`from_parts`) and not from the text.
    from_file: bool,
}

/// What a `ReadingDecode` of all three steps holds besides the exemptions, as lists: `floor_mc` and `mass` ascending by (syllable id, character), `norm` by
/// syllable id. The form `load-derived.sjld` stores (docs/spec/load-derived-binary.md).
#[derive(Clone, PartialEq, Debug)]
pub struct Parts {
    pub floor_mc: Vec<(u32, char, f64)>,
    pub no_count: Option<f64>,
    pub mass: Vec<(u32, char, f64)>,
    pub norm: Vec<(u32, f64)>,
}

impl ReadingDecode {
    /// The table that has these parts, all three steps done; `with_exempt` gives it the exemptions, which the steps have read already.
    pub fn from_parts(p: Parts) -> ReadingDecode {
        let pairs = |v: Vec<(u32, char, f64)>| v.into_iter().map(|(syl, c, t)| ((syl, c), t)).collect();
        ReadingDecode {
            floor_mc: pairs(p.floor_mc),
            no_count: p.no_count,
            exempt: HashSet::new(),
            exempt_sha8: String::new(),
            mass: pairs(p.mass),
            mass_built: true,
            norm: p.norm.into_iter().collect(),
            norm_built: true,
            table: None,
            from_file: true,
        }
    }

    pub fn parts(&self) -> Parts {
        let pairs = |m: &HashMap<(u32, char), f64>| {
            let mut v: Vec<(u32, char, f64)> = m.iter().map(|(&(syl, c), &t)| (syl, c, t)).collect();
            v.sort_unstable_by_key(|&(syl, c, _)| (syl, c));
            v
        };
        let mut norm: Vec<(u32, f64)> = self.norm.iter().map(|(&syl, &k)| (syl, k)).collect();
        norm.sort_unstable_by_key(|&(syl, _)| syl);
        Parts { floor_mc: pairs(&self.floor_mc), no_count: self.no_count, mass: pairs(&self.mass), norm }
    }

    /// Whether the two tables answer alike: the same steps, exemptions and parts, every number bit for bit. Where they came from does not count.
    pub fn same_bits(&self, o: &ReadingDecode) -> bool {
        let bits = |p: Parts| {
            let pairs = |v: Vec<(u32, char, f64)>| v.into_iter().map(|(syl, c, t)| (syl, c, t.to_bits())).collect::<Vec<_>>();
            (pairs(p.floor_mc), p.no_count.map(f64::to_bits), pairs(p.mass), p.norm.into_iter().map(|(syl, k)| (syl, k.to_bits())).collect::<Vec<_>>())
        };
        self.table.is_none() && o.table.is_none() && self.exempt == o.exempt && self.tag() == o.tag() && bits(self.parts()) == bits(o.parts())
    }

    /// Where the table came from (docs/spec/load-derived-binary.md §5): `file` or `text`.
    pub fn source(&self) -> &'static str {
        if self.from_file { "file" } else { "text" }
    }

    pub fn new(lex: &Lexicon, base_text: &str) -> ReadingDecode {
        Self::new_from_reader(lex, base_text.as_bytes()).expect("a byte slice is valid UTF-8 and reads without error")
    }

    /// `new` with the text of `bopomola-data.txt` read line by line (`engine::load_reading_decode`), so the 7.5 MB file is never held whole. The
    /// same table, bit for bit; an error of the reader (the file is not UTF-8, an I/O error) is returned, also when no character needs the rows.
    pub fn new_from_reader(lex: &Lexicon, base: impl BufRead) -> std::io::Result<ReadingDecode> {
        let (floor_mc, no_count) = build_floor_mc(lex, base)?;
        Ok(ReadingDecode { floor_mc, no_count, exempt: HashSet::new(), exempt_sha8: String::new(), mass: HashMap::new(), mass_built: false, norm: HashMap::new(), norm_built: false, table: None, from_file: false })
    }

    /// Evaluation only: replaces the built-in t by `text`, one `character TAB reading TAB t` row per line (the format of `dump_table`), t being the value
    /// before the `LAMBDA * max(t, -CAP)` step. A pair of the lexicon the text lacks reads t = 0. A malformed row, a character or reading the lexicon has
    /// no single-character pair for, or a pair twice is an error naming the line.
    pub fn with_table(mut self, lex: &Lexicon, text: &str) -> Result<ReadingDecode, String> {
        let mut table = HashMap::new();
        for (i, l) in text.lines().enumerate() {
            let n = i + 1;
            let bad = || format!("line {n}: not `character TAB reading TAB value`");
            let mut f = l.split('\t');
            let (Some(w), Some(syl), Some(t), None) = (f.next(), f.next(), f.next(), f.next()) else { return Err(bad()) };
            let (mut cs, t) = (w.chars(), t.parse::<f64>().ok().filter(|t| t.is_finite()));
            let (Some(c), None, Some(t)) = (cs.next(), cs.next(), t) else { return Err(bad()) };
            let Some(id) = lex.syl_id(syl).filter(|_| lex.syllable_score(syl, w).is_some()) else {
                return Err(format!("line {n}: the lexicon has no single-character pair {w} {syl}"));
            };
            if table.insert((id, c), t).is_some() {
                return Err(format!("line {n}: the pair is twice in the table"));
            }
        }
        self.table = Some(table);
        Ok(self)
    }

    /// Evaluation only: the table `logp` uses now in the format `with_table` reads: one row per (single character, reading) pair of every character with at
    /// least two single-character readings (the others read t = 0), sorted by character then reading, t in Rust's shortest round-trip float text so
    /// reading it back changes nothing.
    pub fn dump_table(&self, lex: &Lexicon) -> String {
        let mut pairs: Vec<(char, String)> = Vec::new();
        for (syl, range) in lex.single_readings() {
            let syl = &lex.syl_names()[syl as usize];
            for p in range {
                let w = lex.entry(p).0;
                let mut cs = w.chars();
                if let (Some(c), None) = (cs.next(), cs.next()) {
                    pairs.push((c, syl.clone()));
                }
            }
        }
        pairs.sort();
        pairs.dedup();
        let mut readings: HashMap<char, usize> = HashMap::new();
        for (c, _) in &pairs {
            *readings.entry(*c).or_default() += 1;
        }
        pairs.iter().filter(|(c, _)| readings[c] >= 2).map(|(c, syl)| format!("{c}\t{syl}\t{:?}\n", self.logp(lex, syl, &c.to_string()).unwrap_or(0.0))).collect()
    }

    /// R1g: the pairs in `text` (`syllable<TAB>character` rows; blank lines and `#` lines skipped) cost 0, whatever the lexicon scores them.
    /// A row that is not a syllable and one character stops the run (`Err`); a pair the lexicon lacks stays harmless (`logp` is `None` for it).
    pub fn with_exempt(mut self, text: &str) -> Result<ReadingDecode, String> {
        self.exempt = parse_exempt(text)?;
        self.exempt_sha8 = sha256_hex(text.as_bytes())[..8].to_string();
        Ok(self)
    }

    /// Reading counts B, variant T3b. A character with at least two single-character readings whose t are all 0 now (so after the exemptions, which is why
    /// this runs after `with_exempt`) and that is a 聲韻字 (at least two of those readings differ once the tone marks are taken away, not only in tone)
    /// gets, for each reading r, t(r) = log10((m(r) + EPS) / (max m + EPS)) where m(r) is the sum of 10^score over the rows of `base_text` (the text
    /// of `bopomola-data.txt`) of at least two characters that read the character r at some position, once per (reading, word) at its largest score, summed
    /// in the order the pairs first occur. Only a t <= `-MASS_MIN_DEDUCTION` is adopted; the other readings, a character no such row reads (all m 0),
    /// the exempt pairs and the `SANDHI` readings stay at 0. `logp` then answers the adopted t.
    pub fn with_mass(self, lex: &Lexicon, base_text: &str) -> ReadingDecode {
        self.with_mass_from_reader(lex, base_text.as_bytes()).expect("a byte slice is valid UTF-8 and reads without error")
    }

    /// `with_mass` with the text read line by line, as `new_from_reader`; the same masses added in the same order, so the same table bit for bit.
    pub fn with_mass_from_reader(mut self, lex: &Lexicon, base: impl BufRead) -> std::io::Result<ReadingDecode> {
        // The single-character readings per character (syllable ids, first occurrence first).
        let lv = lex.startup_view();
        let mut by_char = ByChar::new(&lv);
        let body = |syl: u32| lex.syl_names()[syl as usize].chars().filter(|c| !TONE_MARKS.contains(c)).collect::<String>();
        by_char.retain(|c, v| {
            let c = c.to_string();
            v.len() >= 2
                && v.iter().all(|x| self.logp_view(&lv, &lex.syl_names()[x.1 as usize], &c) == Some(0.0))
                && v.iter().map(|x| body(x.1)).collect::<HashSet<_>>().len() >= 2
        });
        drop(lv);
        let mut m: HashMap<(u32, char), f64> = HashMap::new();
        for (reading, word, score) in MultiRows::read(base, |c| by_char.has(c), MultiRows::MASS_ROWS)?.iter() {
            for (c, syl) in word.chars().zip(reading.split('-')) {
                if let (Some(r), Some(id)) = (by_char.at.get(&c), lex.syl_id(syl)) {
                    if by_char.list[r.clone()].iter().any(|e| e.1 == id) {
                        *m.entry((id, c)).or_insert(0.0) += 10f64.powf(score);
                    }
                }
            }
        }
        for (c, readings) in by_char.iter() {
            let mx = readings.iter().map(|x| m.get(&(x.1, c)).copied().unwrap_or(0.0)).fold(0.0, f64::max);
            if mx == 0.0 {
                continue;
            }
            for &(_, s, _) in readings {
                // A mass that overflows to inf (a score above about 308): inf/inf is the largest mass itself, so t = 0 (not NaN); x/inf saturates
                // like the other t sources instead of giving -inf.
                let ratio = (m.get(&(s, c)).copied().unwrap_or(0.0) + MASS_EPS) / (mx + MASS_EPS);
                let t = if ratio.is_nan() { 0.0 } else { ratio.log10().max(f64::MIN) };
                let syl = lex.syl_names()[s as usize].as_str();
                let exempt = SANDHI.contains(&(syl, c.to_string().as_str())) || self.exempt.contains(&(syl.to_string(), c));
                if mass_adopts(t) && !exempt {
                    self.mass.insert((s, c), t);
                }
            }
        }
        self.mass_built = true;
        Ok(self)
    }

    /// The syllable normalisation (docs/spec/decoder.md §5); runs last, after `with_exempt` and `with_mass`, whose t it reads. The term ranks the single
    /// characters of one typed syllable; a deduction every counted character of the syllable shares tells none of them apart and only makes the
    /// syllable's single characters lose to multi-character words (which pay no term) and to characters without a count. So, per one-syllable reading r:
    /// among the single characters under r whose lexicon score (largest over duplicate rows) is above the lexicon's no-count score (the score most
    /// single-character pairs share), k(r) = the largest t; when k(r) < 0 every single character under r answers `min(0, t - k(r))` from `logp`.
    /// A syllable with an uncharged counted character, or with no counted character, is unchanged.
    pub fn with_syllable_norm(mut self, lex: &Lexicon) -> ReadingDecode {
        self.norm.clear();
        let lv = lex.startup_view();
        let mut by_syl: HashMap<u32, Vec<(char, f64)>> = HashMap::new();
        for (syl, range) in lv.single_readings() {
            let v = by_syl.entry(syl).or_default();
            for p in range {
                let (w, s) = lv.entry(p);
                let mut cs = w.chars();
                if let (Some(c), None) = (cs.next(), cs.next()) {
                    match v.iter_mut().find(|(x, _)| *x == c) {
                        Some(e) => e.1 = e.1.max(s),
                        None => v.push((c, s)),
                    }
                }
            }
        }
        self.norm_built = true;
        let Some(no_count) = self.no_count else { return self };
        for (syl, cs) in &by_syl {
            let name = &lex.syl_names()[*syl as usize];
            let k = cs.iter().filter(|&&(_, s)| s > no_count).filter_map(|&(c, _)| self.logp_view(&lv, name, &c.to_string())).fold(f64::NEG_INFINITY, f64::max);
            if k.is_finite() && k < 0.0 {
                self.norm.insert(*syl, k);
            }
        }
        self
    }

    /// The summary-line tag of a run that decodes with this table: `+rd`, then `+rx:<sha8 of the exempt list>` once `with_exempt` gave one, then `+rm`
    /// once `with_mass` ran, then `+rn` once `with_syllable_norm` ran (the CLI and the replay print it at the end of every setting's tag).
    pub fn tag(&self) -> String {
        let rx = if self.exempt_sha8.is_empty() { String::new() } else { format!("+rx:{}", self.exempt_sha8) };
        format!("+rd{rx}{}{}", if self.mass_built { "+rm" } else { "" }, if self.norm_built { "+rn" } else { "" })
    }

    /// log10 P(reading | word) of the single-character word `word` read `syl`, relative to the word's best reading (<= 0): the lexicon's score
    /// minus the word's best score (the research's `lex_logp`), the mc value for an uncounted floor pair (`LEX_FLOOR` or secondary `no_count`),
    /// the mass value for a pair `with_mass` adopted (never an exempt or `SANDHI` pair, which stay 0), and 0 for a `SANDHI` or exempt pair; last, on a
    /// syllable `with_syllable_norm` recorded a k for, `min(0, t - k)`. `floor_cap` clips the mc value of a floor pair where it is read
    /// (`f64::INFINITY`: not clipped; `term_for_auto` passes `AUTO_FLOOR_CAP`). `None` when the
    /// lexicon has no such pair. The scores are the raw lexicon's (largest over duplicate rows), before capping, demotion and learning.
    fn logp_with(
        &self,
        lex: &Lexicon,
        syl: &str,
        word: &str,
        syl_score: impl FnOnce(&str, &str) -> Option<f64>,
        best_score: impl FnOnce(&str) -> Option<f64>,
        floor_cap: f64,
    ) -> Option<f64> {
        if let Some(tb) = &self.table {
            syl_score(syl, word)?;
            let mut cs = word.chars();
            return Some(match (cs.next(), cs.next(), lex.syl_id(syl)) {
                (Some(c), None, Some(id)) => tb.get(&(id, c)).copied().unwrap_or(0.0),
                _ => 0.0,
            });
        }
        let (s, best) = (syl_score(syl, word)?, best_score(word)?);
        // Same saturation as `build_floor_mc`: only an overflow to -inf changes.
        let mut t = (s - best).max(f64::MIN);
        let single = {
            let mut cs = word.chars();
            match (cs.next(), cs.next()) {
                (Some(c), None) => Some(c),
                _ => None,
            }
        };
        if let Some(c) = single {
            if is_floor_pair(s, best, self.no_count) {
                t = lex.syl_id(syl).and_then(|id| self.floor_mc.get(&(id, c))).map(|v| v.max(-floor_cap)).unwrap_or(t);
            }
            if !self.mass.is_empty() {
                t = lex.syl_id(syl).and_then(|id| self.mass.get(&(id, c))).copied().unwrap_or(t);
            }
        }
        if SANDHI.contains(&(syl, word)) || single.is_some_and(|c| self.exempt.contains(&(syl.to_string(), c))) {
            t = 0.0;
        }
        if let Some(k) = single.and_then(|_| lex.syl_id(syl)).and_then(|id| self.norm.get(&id)) {
            t = (t - k).min(0.0);
        }
        Some(t)
    }

    fn logp_view(&self, lv: &crate::LexStartupView<'_>, syl: &str, word: &str) -> Option<f64> {
        self.logp_with(lv.lex(), syl, word, |s, w| lv.syllable_score(s, w), |w| lv.best_word_score(w), f64::INFINITY)
    }

    pub fn logp(&self, lex: &Lexicon, syl: &str, word: &str) -> Option<f64> {
        self.logp_with(lex, syl, word, |s, w| lex.syllable_score(s, w), |w| lex.best_word_score(w), f64::INFINITY)
    }

    /// The term the English-or-Zhuyin comparison reads (docs/spec/english-mixed.md §16.3): `term`, except that a floor pair's `floor_mc` value is
    /// clipped at `-AUTO_FLOOR_CAP` at the step `logp_with` reads it, before the mass rule, the exemptions and the syllable normalisation (whose k
    /// stays as built). With a table read from a file (`with_table`, research only) there is no floor information and it equals `term`.
    pub fn term_for_auto(&self, lex: &Lexicon, syl: &str, word: &str) -> f64 {
        if word.chars().count() != 1 {
            return 0.0;
        }
        self.logp_with(lex, syl, word, |s, w| lex.syllable_score(s, w), |w| lex.best_word_score(w), AUTO_FLOOR_CAP).map_or(0.0, |t| LAMBDA * t.max(-CAP))
    }

    /// The term one single-character word adds to a path: `LAMBDA * max(logp, -CAP)`; 0 for a pair the lexicon lacks and for any word of
    /// more than one character (a one-syllable multi-character entry is not a reading of a character).
    pub fn term(&self, lex: &Lexicon, syl: &str, word: &str) -> f64 {
        if word.chars().count() != 1 {
            return 0.0;
        }
        self.logp(lex, syl, word).map_or(0.0, |t| LAMBDA * t.max(-CAP))
    }

    /// `term` of the one-character `word` for a caller that has its two scores: `score` under the reading `syl` (`Lexicon::syllable_score`) and `best`
    /// under any (`Lexicon::best_word_score`).
    pub(crate) fn term_of(&self, lex: &Lexicon, syl: &str, word: &str, score: f64, best: Option<f64>) -> f64 {
        self.logp_with(lex, syl, word, |_, _| Some(score), |_| best, f64::INFINITY).map_or(0.0, |t| LAMBDA * t.max(-CAP))
    }
}

/// Tests build the table through `engine::load_reading_decode`, the one function the engine and the CLIs call: a data directory of two files.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// `base` is the text of `bopomola-data.txt` (the lexicon is parsed from it, plus `overlay` when given), `exempt` that of `std-exempt.tsv`.
    /// `Err` is the loader's error as a string.
    pub fn try_built(base: &str, overlay: Option<&str>, exempt: &str) -> Result<(Lexicon, ReadingDecode), String> {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("shanjie-reading-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bopomola-data.txt"), base).unwrap();
        std::fs::write(dir.join(crate::engine::READING_EXEMPT_FILE), exempt).unwrap();
        let lex = Lexicon::parse_with(base, overlay).unwrap();
        let rd = crate::engine::load_reading_decode(&lex, &dir).map_err(|e| e.to_string());
        let _ = std::fs::remove_dir_all(&dir);
        rd.map(|rd| (lex, rd))
    }

    pub fn built(base: &str, overlay: Option<&str>, exempt: &str) -> (Lexicon, ReadingDecode) {
        try_built(base, overlay, exempt).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{built, try_built};
    use super::*;

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "{a} vs {b}");
    }

    fn mk(base: &str) -> (Lexicon, ReadingDecode) {
        built(base, None, "")
    }

    /// 甲 has three readings (a -1.0 twice over, b -3.0, c -9.0: the duplicate row a -5.0 loses to a -1.0), 乙 ties under a and b, 丁 has one reading,
    /// and 甲甲 is a two-character word whose characters would score -2 each if they were counted.
    const LEX: &str = "a 甲 -1.0\nb 甲 -3.0\nc 甲 -9.0\na 甲 -5.0\na 乙 -2.0\nb 乙 -2.0\nd 丁 -7.0\na-a 甲甲 -5.0\n";

    /// A single-character word is scored against its own best reading (the largest over its rows, duplicates included); a tie with the best
    /// or the only reading is 0; a rare reading is penalised, a missing pair is `None` and adds 0.
    #[test]
    fn a_rare_reading_is_penalised_against_the_words_best() {
        let (lex, rd) = mk(LEX);
        close(rd.logp(&lex, "b", "甲").unwrap(), -2.0);
        close(rd.logp(&lex, "a", "甲").unwrap(), 0.0);
        close(rd.logp(&lex, "b", "乙").unwrap(), 0.0);
        close(rd.logp(&lex, "d", "丁").unwrap(), 0.0);
        assert!(rd.logp(&lex, "z", "甲").is_none() && rd.logp(&lex, "a", "戊").is_none());
        close(rd.term(&lex, "b", "甲"), LAMBDA * -2.0);
        close(rd.term(&lex, "z", "甲"), 0.0);
        close(rd.term(&lex, "a", "甲"), 0.0);
    }

    /// A one-syllable entry whose word has two characters is not a character's reading: the term is 0 whatever the lexicon scores it.
    #[test]
    fn a_multi_character_word_gets_no_term() {
        // the base file drops such a row; an overlay row (pack, learned word) can carry one
        let base = "a 甲 -1.0\nb 甲 -3.0\n";
        let (lex, rd) = built(base, Some("b\t甲乙\t-9.0\tx\n"), "");
        close(rd.term(&lex, "b", "甲"), LAMBDA * -2.0);
        assert!(rd.logp(&lex, "b", "甲乙").is_some());
        close(rd.term(&lex, "b", "甲乙"), 0.0);
    }

    /// The term is clipped at -CAP before it is weighted (-8 becomes -4, so -8.0 with LAMBDA 2).
    #[test]
    fn the_term_is_clipped_at_cap() {
        assert_eq!((LAMBDA, CAP), (2.0, 4.0));
        let (lex, rd) = mk(LEX);
        close(rd.logp(&lex, "c", "甲").unwrap(), -8.0);
        close(rd.term(&lex, "c", "甲"), -LAMBDA * CAP);
    }

    /// The three sandhi readings cost 0 where the rule would charge them; the same character's other readings and other characters do not.
    #[test]
    fn sandhi_readings_are_free() {
        let (lex, rd) = mk("ㄧ 一 -1.0\nㄧˊ 一 -5.0\nㄧˋ 一 -4.0\nㄧㄠ 一 -9.0\nㄅㄨˋ 不 -1.0\nㄅㄨˊ 不 -1.0\nㄅㄨ 不 -5.0\nㄧˊ 乙 -5.0\nㄧ 乙 -1.0\n");
        close(rd.logp(&lex, "ㄧˊ", "一").unwrap(), 0.0);
        close(rd.logp(&lex, "ㄧˋ", "一").unwrap(), 0.0);
        close(rd.logp(&lex, "ㄅㄨˊ", "不").unwrap(), 0.0);
        close(rd.logp(&lex, "ㄅㄨ", "不").unwrap(), -4.0);
        close(rd.logp(&lex, "ㄧㄠ", "一").unwrap(), -8.0);
        close(rd.logp(&lex, "ㄧˊ", "乙").unwrap(), -4.0);
    }

    /// The mc value of a floor pair: 長 has a count reading a (-1.0) and two floor readings, b and c. The base word 長長 reads b then a (its repeated
    /// row counts once, at the larger score -2.0), so M(b) = 10^-6.8 + 10^-2.0, M(a) = 10^-1.0 + 10^-2.0, M(c) = 10^-6.8, and each reading's value is
    /// `log10 M - max log10 M`, not capped (only the term's `CAP` clips it). A floor character whose only reading is the floor one is its own best (0).
    #[test]
    fn floor_pairs_take_the_mc_value() {
        let base = "a 長 -1.0\nb 長 -6.8\nc 長 -6.8\nb-a 長長 -3.0\nb-a 長長 -2.0\nd 短 -6.8\nd-a 短短 -2.0\n_x _y 0\n# c\n";
        let (lex, rd) = mk(base);
        let best = (10f64.powf(-1.0) + 10f64.powf(-2.0)).log10();
        let want = (10f64.powf(-6.8) + 10f64.powf(-2.0)).log10() - best;
        close(rd.logp(&lex, "b", "長").unwrap(), want);
        close(rd.term(&lex, "b", "長"), LAMBDA * want.max(-CAP));
        close(rd.logp(&lex, "a", "長").unwrap(), 0.0);
        // c is a floor reading no multi-character word reads: its own mass against the best
        close(rd.logp(&lex, "c", "長").unwrap(), (10f64.powf(-6.8)).log10() - best);
        close(rd.term(&lex, "c", "長"), -LAMBDA * CAP);
        // 短's only reading is the floor one: its best reading is itself
        close(rd.logp(&lex, "d", "短").unwrap(), 0.0);
        // with no multi-character word at all the pair costs its lexicon difference
        let (lex, rd) = mk("a 長 -1.0\nb 長 -6.8\n");
        close(rd.logp(&lex, "b", "長").unwrap(), (10f64.powf(-6.8)).log10() - (10f64.powf(-1.0)).log10());
    }

    /// OS-REV-1: the comparison's term clips a floor pair's mc value at -AUTO_FLOOR_CAP where it is read, before the syllable normalisation.
    #[test]
    fn the_comparison_reads_floor_values_clipped_before_the_norm() {
        assert_eq!(AUTO_FLOOR_CAP, 1.5);
        // (a) no k on the syllable: c 長 is a floor pair no multi-character word reads, about -5.79 against the best; term clips at -CAP,
        // the comparison at -AUTO_FLOOR_CAP
        let base = "a 長 -1.0\nb 長 -6.8\nc 長 -6.8\nb-a 長長 -3.0\nb-a 長長 -2.0\nd 短 -6.8\nd-a 短短 -2.0\n_x _y 0\n# c\n";
        let (lex, rd) = mk(base);
        close(rd.term(&lex, "c", "長"), -LAMBDA * CAP);
        close(rd.term_for_auto(&lex, "c", "長"), -LAMBDA * AUTO_FLOOR_CAP);
        // b 長 is a floor pair above the clip: both read the same value
        close(rd.term_for_auto(&lex, "b", "長"), rd.term(&lex, "b", "長"));
        // (b) a floor pair on a syllable with k < 0: under b, 乙 is counted at -2 against its best and 長 is a floor pair whose mc is about -5.8,
        // so k(b) = -2; term = LAMBDA * max(min(0, mc - k), -CAP), the comparison min(0, max(mc, -1.5) - k) = 0 (clipping the final value would give -3.0)
        let base = "a 長 -1.0\nb 長 -6.8\nb-a 長乙 -9.0\na 乙 -1.0\nb 乙 -3.0\nc 丙 -7.9\nd 丁 -7.9\ne 戊 -7.9\n";
        let (lex, rd) = mk(base);
        let mc = (10f64.powf(-6.8) + 10f64.powf(-9.0)).log10() - (-1.0);
        let k: f64 = -2.0;
        close(rd.logp(&lex, "b", "乙").unwrap(), (-2.0 - k).min(0.0));
        close(rd.term(&lex, "b", "長"), LAMBDA * (mc - k).min(0.0).max(-CAP));
        close(rd.term_for_auto(&lex, "b", "長"), LAMBDA * (mc.max(-AUTO_FLOOR_CAP) - k).min(0.0));
        close(rd.term_for_auto(&lex, "b", "長"), 0.0);
        // (c) everything that is not a floor pair reads the same: a rare counted reading, a sandhi reading, an exempt pair, a multi-character word
        let (lex, rd) = mk(LEX);
        for (syl, w) in [("b", "甲"), ("c", "甲"), ("a", "甲"), ("a", "甲甲"), ("z", "甲")] {
            assert_eq!(rd.term_for_auto(&lex, syl, w), rd.term(&lex, syl, w), "term_for_auto differs from term on a pair that is not a floor pair");
        }
        let (lex, rd) = mk("ㄧ 一 -1.0\nㄧˊ 一 -6.8\nㄧˋ 一 -6.8\nㄧ-a 一丙 -2.0\na 丙 -1.0\n");
        assert_eq!(rd.term_for_auto(&lex, "ㄧˊ", "一"), rd.term(&lex, "ㄧˊ", "一"));
        let (lex, rd) = built(LEX, None, "b\t甲\n");
        assert_eq!(rd.term_for_auto(&lex, "b", "甲"), 0.0);
    }

    /// Scores so low that every 10^s underflows to 0 still give a finite floor value (the masses are summed shifted by their largest score), and the
    /// table `dump_table` writes loads again: no_count is -400 (three pairs share it), so b 甲 is a floor pair at -400 - (-399).
    #[test]
    fn a_floor_value_stays_finite_when_the_masses_underflow() {
        let (lex, rd) = mk("a 甲 -399\nb 甲 -400\nc 乙 -400\nd 丙 -400\n");
        close(rd.logp(&lex, "b", "甲").unwrap(), -1.0);
        close(rd.logp(&lex, "a", "甲").unwrap(), 0.0);
        let dump = rd.dump_table(&lex);
        let back = mk("a 甲 -399\nb 甲 -400\nc 乙 -400\nd 丙 -400\n").1.with_table(&lex, &dump).unwrap_or_else(|_| panic!("the dump does not load back"));
        close(back.logp(&lex, "b", "甲").unwrap(), -1.0);
        // with multi-character masses that underflow too (甲甲 reads b then a, 甲乙 reads b twice for 甲 once): M(b) = 3·10^-400, M(a) = 1.1·10^-399
        let (lex, rd) = mk("a 甲 -399\nb 甲 -400\nc 乙 -400\nd 丙 -400\nb-a 甲甲 -400\nb-b 甲乙 -400\n");
        close(rd.logp(&lex, "b", "甲").unwrap(), 3f64.log10() - 1.0 - 1.1f64.log10());
        // finite extremes whose difference overflows: the value saturates at f64::MIN and the dump still loads
        let base = "a 甲 1e308\nb 甲 -1e308\nc 乙 -1e308\nd 丙 -1e308\n";
        let (lex, rd) = mk(base);
        assert_eq!(rd.logp(&lex, "b", "甲").unwrap(), f64::MIN);
        let back = mk(base).1.with_table(&lex, &rd.dump_table(&lex)).unwrap_or_else(|_| panic!("the dump does not load back"));
        assert_eq!(back.logp(&lex, "b", "甲").unwrap(), f64::MIN);
        // a multi-character mass that overflows to inf (score 400) puts 甲 into with_mass: every value of the full build stays finite and reloads
        let base = "a 甲 0\nb 甲 -6.8\nb-b 甲甲 400\n";
        let (lex, rd) = mk(base);
        let dump = rd.dump_table(&lex);
        let bad = dump.lines().filter(|l| !l.rsplit('\t').next().and_then(|t| t.parse::<f64>().ok()).is_some_and(f64::is_finite)).count();
        assert_eq!(bad, 0, "dump values that are not finite numbers");
        assert!(mk(base).1.with_table(&lex, &dump).is_ok(), "the dump does not load back");
        // the reading with the overflowing mass (b) is the most attested one: it is not penalised, and not below a
        assert_eq!(rd.logp(&lex, "b", "甲").unwrap(), 0.0);
        assert!(rd.logp(&lex, "b", "甲").unwrap() >= rd.logp(&lex, "a", "甲").unwrap(), "reading order mismatch");
    }

    /// A `SANDHI` reading that sits at `LEX_FLOOR` or `no_count` still costs 0: `SANDHI` overrides `floor_mc`.
    #[test]
    fn sandhi_at_floor_stays_zero() {
        let base = "ㄧ 一 -1.0\nㄧˊ 一 -6.8\nㄧˋ 一 -6.8\nㄅㄨˋ 不 -1.0\nㄅㄨˊ 不 -7.9\n\
            a 丙 -7.9\nb 丁 -7.9\nc 戊 -7.9\n\
            ㄧ-a 一丙 -2.0\nㄧˋ-a 一丙 -4.0\nㄅㄨˋ-a 不丙 -2.0\n";
        let (lex, rd) = mk(base);
        close(rd.logp(&lex, "ㄧˊ", "一").unwrap(), 0.0);
        close(rd.logp(&lex, "ㄧˋ", "一").unwrap(), 0.0);
        close(rd.logp(&lex, "ㄅㄨˊ", "不").unwrap(), 0.0);
        close(rd.term(&lex, "ㄧˊ", "一"), 0.0);
        close(rd.term(&lex, "ㄧˋ", "一"), 0.0);
        close(rd.term(&lex, "ㄅㄨˊ", "不"), 0.0);
    }

    /// An uncounted secondary reading at `no_count` (< `LEX_FLOOR`) uses `floor_mc`, while a character whose every
    /// reading sits at `no_count` stays tied at 0 so `with_mass` settles it as before, and a rare counted character with
    /// `no_count < best < LEX_FLOOR` never gets inverted below its uncounted secondary reading.
    #[test]
    fn no_count_secondary_uses_floor_mc_while_uncounted_char_keeps_mass() {
        // no_count = -7.9 (shared by 6 pairs, below LEX_FLOOR = -6.8).
        // 哇 has counted primary ㄨㄚ (-2.0), uncounted secondary ㄨㄚ˙ (-7.9, multi-char mass 10^-2.5), and uncounted ㄨㄛ (-7.9, no multi-char word).
        // 莎 has ALL readings at -7.9 (different bodies ㄕㄚ / ㄙㄨㄛ): stays tied at 0 before with_mass, then settled by with_mass.
        // 丁 has rare counted primary d (-7.3, between no_count and LEX_FLOOR) and uncounted secondary e (-7.9, no multi-char word): e stays at -0.6 < 0.0.
        let base = "ㄨㄚ 哇 -2.0\nㄨㄚ˙ 哇 -7.9\nㄨㄛ 哇 -7.9\n\
            ㄕㄚ 莎 -7.9\nㄙㄨㄛ 莎 -7.9\n\
            d 丁 -7.3\ne 丁 -7.9\n\
            a 丙 -7.9\n\
            ㄨㄚ-a 哇丙 -2.0\nㄨㄚ˙-a 哇丙 -2.5\n\
            ㄕㄚ-a 莎丙 -2.0\nㄙㄨㄛ-a 莎丙 -5.0\n";
        let lex = Lexicon::parse(base).unwrap();
        let before_mass = ReadingDecode::new(&lex, base);
        let best_wa = (10f64.powf(-2.0) + 10f64.powf(-2.0)).log10();
        let want_wa_dot = (10f64.powf(-7.9) + 10f64.powf(-2.5)).log10() - best_wa;
        let want_wa_o = -7.9 - best_wa;
        close(before_mass.logp(&lex, "ㄨㄚ", "哇").unwrap(), 0.0);
        close(before_mass.logp(&lex, "ㄨㄚ˙", "哇").unwrap(), want_wa_dot);
        assert!(want_wa_o < want_wa_dot && want_wa_dot < 0.0, "multi-char mass lifts ㄨㄚ˙ above ㄨㄛ: {want_wa_dot} vs {want_wa_o}");
        close(before_mass.logp(&lex, "ㄨㄛ", "哇").unwrap(), want_wa_o);
        // 丁's rare counted primary (-7.3) stays strictly ahead of uncounted secondary (-7.9).
        close(before_mass.logp(&lex, "d", "丁").unwrap(), 0.0);
        close(before_mass.logp(&lex, "e", "丁").unwrap(), -0.6);
        // 莎 is completely uncounted: both readings stay 0.0 before with_mass.
        close(before_mass.logp(&lex, "ㄕㄚ", "莎").unwrap(), 0.0);
        close(before_mass.logp(&lex, "ㄙㄨㄛ", "莎").unwrap(), 0.0);
        // After with_mass, 莎 ㄙㄨㄛ gets mass_ratio(1e-5, 1e-2) ≈ -3.0.
        let after_mass = before_mass.with_mass(&lex, base);
        close(after_mass.logp(&lex, "ㄙㄨㄛ", "莎").unwrap(), mass_ratio(1e-5, 1e-2));
        close(after_mass.logp(&lex, "ㄨㄚ˙", "哇").unwrap(), want_wa_dot);
        close(after_mass.logp(&lex, "ㄨㄛ", "哇").unwrap(), want_wa_o);
        close(after_mass.logp(&lex, "e", "丁").unwrap(), -0.6);
    }

    /// R1g: an exempt pair scores 0 (its lexicon difference is -2.0 without the list), a rare pair that is not on the list still gets the term,
    /// the list's comments and blank lines are skipped, and a malformed row is a load error naming std-exempt.tsv, never a table without it.
    #[test]
    fn an_exempt_pair_scores_zero_and_the_rest_keep_the_term() {
        let (lex, rd) = built(LEX, None, "# header\n\nb\t甲\nz\t乙\n");
        close(rd.logp(&lex, "b", "甲").unwrap(), 0.0);
        close(rd.term(&lex, "b", "甲"), 0.0);
        close(rd.term(&lex, "c", "甲"), -LAMBDA * CAP);
        assert!(rd.logp(&lex, "z", "乙").is_none(), "an exempt pair the lexicon lacks is still absent");
        for bad in ["b\t甲乙\n", "b 甲\n", "b\t甲\textra\n", "\t甲\n"] {
            let e = try_built(LEX, None, bad).err().unwrap_or_else(|| panic!("{bad:?} loaded"));
            assert!(e.contains("std-exempt.tsv"), "{e}");
        }
    }

    /// Evaluation only: the dump lists the pairs of characters with at least two single-character readings (the exempt and sandhi ones as 0), and
    /// read back it changes no `logp` or `term` bit; a changed row changes that pair only, a pair the table lacks is 0, and a malformed row, an
    /// unknown pair or a pair twice is an error naming the line.
    #[test]
    fn a_table_replaces_the_built_in_values() {
        let base = "a 長 -1.0\nb 長 -6.8\nb-a 長長 -2.0\na 甲 -1.0\nb 甲 -3.0\nc 甲 -9.0\nㄧˊ 一 -5.0\nㄧ 一 -1.0\nd 乙 -4.0\n";
        let (lex, rd) = built(base, None, "c\t甲\n");
        let dump = rd.dump_table(&lex);
        assert_eq!(dump.lines().count(), 7, "乙 has one reading and is left out: {dump}");
        assert!(dump.contains("甲\tc\t0.0\n") && dump.contains("一\tㄧˊ\t0.0\n") && !dump.contains('乙'));
        let rd2 = ReadingDecode::new(&lex, base).with_table(&lex, &dump).unwrap();
        for syl_w in [("a", "長"), ("b", "長"), ("a", "甲"), ("b", "甲"), ("c", "甲"), ("ㄧˊ", "一"), ("ㄧ", "一"), ("d", "乙")] {
            assert_eq!(rd.logp(&lex, syl_w.0, syl_w.1).map(f64::to_bits), rd2.logp(&lex, syl_w.0, syl_w.1).map(f64::to_bits), "{syl_w:?}");
            assert_eq!(rd.term(&lex, syl_w.0, syl_w.1).to_bits(), rd2.term(&lex, syl_w.0, syl_w.1).to_bits(), "{syl_w:?}");
        }
        assert_eq!(rd2.dump_table(&lex), dump, "the dump of a table is the table");
        let rd3 = ReadingDecode::new(&lex, base).with_table(&lex, "甲\tb\t-0.5\n").unwrap();
        close(rd3.logp(&lex, "b", "甲").unwrap(), -0.5);
        close(rd3.logp(&lex, "c", "甲").unwrap(), 0.0);
        close(rd3.logp(&lex, "ㄧˊ", "一").unwrap(), 0.0);
        assert!(rd3.logp(&lex, "z", "甲").is_none());
        for (bad, line) in [("甲\tb\t-1\n甲\tb\n", 2), ("甲\tb\tx\n", 1), ("甲甲\tb\t0\n", 1), ("甲\tb\t0\textra\n", 1), ("甲\tb\tNaN\n", 1), ("甲\tb\t0\n甲\tb\t1\n", 2), ("甲\tz\t0\n", 1), ("戊\ta\t0\n", 1), ("甲\ta\t0\n甲\td\t0\n", 2)] {
            let e = ReadingDecode::new(&lex, base).with_table(&lex, bad).err().unwrap_or_else(|| panic!("{bad:?} loaded"));
            assert!(e.starts_with(&format!("line {line}:")), "{bad:?}: {e}");
        }
    }

    /// The tag names the exempt list: `+rd+rx:` and the first 8 hex of the SHA-256 of its text; `+rm` follows once `with_mass` ran and `+rn` once
    /// `with_syllable_norm` ran (the loader runs both; the hand-built tables below run neither).
    #[test]
    fn the_tag_carries_the_exempt_lists_hash() {
        let (_, rd) = built(LEX, None, "b\t甲\n");
        assert_eq!(rd.tag(), format!("+rd+rx:{}+rm+rn", &crate::eval::sha256_hex("b\t甲\n".as_bytes())[..8]));
        let plain = ReadingDecode::new(&Lexicon::parse(LEX).unwrap(), LEX);
        assert_eq!(plain.tag(), "+rd");
        assert_eq!(plain.with_exempt("b\t甲\n").unwrap().tag(), format!("+rd+rx:{}", &crate::eval::sha256_hex("b\t甲\n".as_bytes())[..8]));
    }

    /// The no-count score is -9 (three pairs share it). x: 甲 (-3 under its best) and 乙 (-4.9 under its best) are the counted ones and both are charged,
    /// so the best of them is freed and the other keeps the difference; 丙 has no count and stays 0. y: 甲 is counted and uncharged there, so 丁 keeps
    /// its deduction. z: 戊's only uncharged companion 己 has no count, so 戊 is freed. w: no counted character, so the uncounted 辛 keeps its deduction.
    const NORM: &str = "a 甲 -1.0\nx 甲 -4.0\ny 甲 -1.0\nb 乙 -1.1\nx 乙 -6.0\nx 丙 -9.0\nc 丁 -1.2\ny 丁 -3.5\nd 戊 -1.3\nz 戊 -2.5\nz 己 -9.0\n\
        e 庚 -9.0\nf 辛 -8.0\nf 辛 -9.5\nw 辛 -9.5\n";

    /// The syllable normalisation: a syllable whose every counted single character is charged stops charging its best one, and nothing else moves.
    #[test]
    fn syllable_norm_frees_the_best_character_of_a_syllable_whose_counted_characters_are_all_charged() {
        let lex = Lexicon::parse(NORM).unwrap();
        let before = ReadingDecode::new(&lex, NORM).with_exempt("").unwrap().with_mass(&lex, NORM);
        close(before.logp(&lex, "x", "甲").unwrap(), -3.0);
        close(before.logp(&lex, "x", "乙").unwrap(), -4.9);
        close(before.logp(&lex, "z", "戊").unwrap(), -1.2);
        assert!(!before.tag().ends_with("+rn"));
        let (lex, rd) = mk(NORM);
        assert!(rd.tag().ends_with("+rm+rn"), "{}", rd.tag());
        close(rd.logp(&lex, "x", "甲").unwrap(), 0.0);
        close(rd.logp(&lex, "x", "乙").unwrap(), -1.9);
        close(rd.term(&lex, "x", "乙"), -LAMBDA * 1.9);
        close(rd.logp(&lex, "x", "丙").unwrap(), 0.0);
        close(rd.logp(&lex, "z", "戊").unwrap(), 0.0);
        close(rd.logp(&lex, "z", "己").unwrap(), 0.0);
        for syl_w in [("a", "甲"), ("y", "甲"), ("b", "乙"), ("c", "丁"), ("y", "丁"), ("d", "戊"), ("e", "庚"), ("f", "辛"), ("w", "辛")] {
            assert_eq!(rd.logp(&lex, syl_w.0, syl_w.1).map(f64::to_bits), before.logp(&lex, syl_w.0, syl_w.1).map(f64::to_bits), "{syl_w:?}");
        }
    }

    /// A syllable with an uncharged counted character is left alone, and so is one without any counted character.
    #[test]
    fn syllable_norm_leaves_a_syllable_with_an_uncharged_counted_character_alone() {
        let (lex, rd) = mk(NORM);
        close(rd.logp(&lex, "y", "甲").unwrap(), 0.0);
        close(rd.logp(&lex, "y", "丁").unwrap(), -2.3);
        close(rd.logp(&lex, "w", "辛").unwrap(), -1.5);
    }

    /// An exempt pair is 0 before the rule, so it is the uncharged counted character of its syllable: it stays 0 and the syllable's other characters
    /// keep their deductions (x: 乙 is exempt, so 甲 stays at -3). Without the exemption the same syllable is normalised (the test above).
    #[test]
    fn syllable_norm_keeps_an_exempt_pair_at_zero_and_its_syllable_unchanged() {
        let (lex, rd) = built(NORM, None, "x\t乙\n");
        close(rd.logp(&lex, "x", "乙").unwrap(), 0.0);
        close(rd.logp(&lex, "x", "甲").unwrap(), -3.0);
        close(rd.logp(&lex, "x", "丙").unwrap(), 0.0);
        close(rd.logp(&lex, "z", "戊").unwrap(), 0.0);
    }

    /// Singles tie at -1 for every character below; the multi-character words give the masses. 甲 (a, b): m(a) = 10^-1, m(b) = 10^-3, so t(b) = -2 and
    /// t(a) = 0. 乙 (a, b): m(a) = 10^-1, m(b) = 10^-1.5, a deduction of 0.5, under 1: both stay 0. 丙 (a, b, c): the third reading has no word at all and
    /// takes log10(1e-9 / (0.1 + 1e-9)), about -8, the table clips it later. 丁 (a, b) has no multi-character word: all m 0, stays 0.
    const TIES: &str = "a 甲 -1.0\nb 甲 -1.0\na 乙 -1.0\nb 乙 -1.0\na 丙 -1.0\nb 丙 -1.0\nc 丙 -1.0\na 丁 -1.0\nb 丁 -1.0\n\
        a-x 甲戊 -1.0\nb-x 甲戊 -3.0\na-x 乙戊 -1.0\nb-x 乙戊 -1.5\na-x 丙戊 -1.0\nb-x 丙戊 -1.0\nx-x 戊戊 -2.0\n";

    fn mass_ratio(m: f64, mx: f64) -> f64 {
        ((m + 1e-9) / (mx + 1e-9)).log10()
    }

    /// A tie the multi-character words settle by at least one order of magnitude is broken (the least likely readings only); a smaller deduction, a
    /// character no word reads and a character with one reading stay at 0; the mass counts a (reading, word) once, at its largest row.
    #[test]
    fn mass_breaks_a_tie_of_at_least_one_order_of_magnitude() {
        assert_eq!(MASS_MIN_DEDUCTION, 1.0);
        let (lex, rd) = mk(TIES);
        close(rd.logp(&lex, "b", "甲").unwrap(), mass_ratio(1e-3, 1e-1));
        close(rd.logp(&lex, "a", "甲").unwrap(), 0.0);
        close(rd.term(&lex, "b", "甲"), LAMBDA * mass_ratio(1e-3, 1e-1));
        for (syl, w) in [("a", "乙"), ("b", "乙"), ("a", "丁"), ("b", "丁"), ("c", "丙")] {
            let want = if (syl, w) == ("c", "丙") { mass_ratio(0.0, 0.1) } else { 0.0 };
            close(rd.logp(&lex, syl, w).unwrap(), want);
        }
        // 丙's a and b tie at the largest mass: 0; c has no word: about -8
        close(rd.logp(&lex, "a", "丙").unwrap(), 0.0);
        close(rd.logp(&lex, "b", "丙").unwrap(), 0.0);
        assert!(rd.logp(&lex, "c", "丙").unwrap() < -7.9);
        // a (reading, word) repeated counts once at its largest row: b-x 甲戊 -3.0 and -4.0 count once, at 10^-3, not 10^-3 + 10^-4
        let (lex2, rd2) = mk(&format!("{TIES}b-x 甲戊 -4.0\nb-x 甲戊 -3.0\n"));
        close(rd2.logp(&lex2, "b", "甲").unwrap(), mass_ratio(1e-3, 1e-1));
        // a character whose readings are not all tied is not touched (甲's b is a plain lexicon difference), nor is a single-reading one
        let (lex3, rd3) = mk(&format!("{TIES}a 己 -1.0\nb 己 -2.0\na-x 己戊 -1.0\nb-x 己戊 -9.0\nd 庚 -1.0\nd-x 庚戊 -1.0\n"));
        close(rd3.logp(&lex3, "b", "己").unwrap(), -1.0);
        close(rd3.logp(&lex3, "d", "庚").unwrap(), 0.0);
    }

    /// The boundary: a deduction of exactly `MASS_MIN_DEDUCTION` is adopted, anything smaller is not; on either side of it by 1e-7 the table follows.
    #[test]
    fn a_deduction_of_exactly_one_is_adopted() {
        assert!(mass_adopts(-1.0) && mass_adopts(-1.0000001) && !mass_adopts(-0.9999999) && !mass_adopts(0.0));
        // reading b has no word, a's mass is 10^s: t(b) = log10(1e-9 / (10^s + 1e-9)) is -1.0000001 for s = -8.0457573796 and -0.9999999 for -8.0457576015
        for (s, adopted) in [("-8.0457573796", true), ("-8.0457576015", false)] {
            let (lex, rd) = mk(&format!("a 甲 -1.0\nb 甲 -1.0\na-x 甲戊 {s}\n"));
            assert_eq!(rd.logp(&lex, "b", "甲").unwrap() < -0.99, adopted, "{s}");
            assert_eq!(rd.logp(&lex, "b", "甲").unwrap() == 0.0, !adopted, "{s}");
        }
    }

    /// Readings that differ only in tone or neutral tone (a 聲調字) are not touched, however far the masses are apart; the readings of a 聲韻字 that
    /// differ in tone as well as in the body are all treated.
    #[test]
    fn a_tone_only_character_is_left_alone() {
        let tones = "ㄅㄚ 甲 -1.0\nㄅㄚˋ 甲 -1.0\nㄅㄚ˙ 甲 -1.0\nㄅㄚ-ㄇ 甲戊 -1.0\nㄅㄚˋ-ㄇ 甲戊 -5.0\n";
        let (lex, rd) = mk(tones);
        for syl in ["ㄅㄚ", "ㄅㄚˋ", "ㄅㄚ˙"] {
            close(rd.logp(&lex, syl, "甲").unwrap(), 0.0);
        }
        let (lex, rd) = mk(&format!("{tones}ㄆㄚˊ 甲 -1.0\nㄆㄚˊ-ㄇ 甲戊 -1.0\n"));
        close(rd.logp(&lex, "ㄅㄚˋ", "甲").unwrap(), mass_ratio(1e-5, 1e-1));
        close(rd.logp(&lex, "ㄅㄚ˙", "甲").unwrap(), mass_ratio(0.0, 1e-1));
        close(rd.logp(&lex, "ㄅㄚ", "甲").unwrap(), 0.0);
    }

    /// An exempt pair and a `SANDHI` reading stay 0 although their mass is the smallest (and they still count in the largest mass); a reading that is
    /// not tied (not all t 0) keeps the character out: 一's ㄧㄠ costs -8 in the lexicon, so 一's other readings are not estimated.
    #[test]
    fn exempt_and_sandhi_readings_stay_free() {
        let base = "ㄅㄨˋ 不 -1.0\nㄅㄨˊ 不 -1.0\nㄈㄡˇ 不 -1.0\nㄅㄨˋ-ㄇ 不戊 -1.0\nㄅㄨˊ-ㄇ 不戊 -4.0\nㄈㄡˇ-ㄇ 不戊 -4.0\n\
                    a 甲 -1.0\nb 甲 -1.0\nc 甲 -1.0\na-x 甲戊 -1.0\nb-x 甲戊 -4.0\nc-x 甲戊 -4.0\n";
        let (lex, rd) = built(base, None, "b\t甲\n");
        // sandhi: ㄅㄨˊ is 0 whatever its mass; the other low-mass reading is estimated
        close(rd.logp(&lex, "ㄅㄨˊ", "不").unwrap(), 0.0);
        close(rd.logp(&lex, "ㄈㄡˇ", "不").unwrap(), mass_ratio(1e-4, 1e-1));
        close(rd.logp(&lex, "ㄅㄨˋ", "不").unwrap(), 0.0);
        // exempt: b of 甲 is 0, c is estimated, a is the largest
        close(rd.logp(&lex, "b", "甲").unwrap(), 0.0);
        close(rd.logp(&lex, "c", "甲").unwrap(), mass_ratio(1e-4, 1e-1));
        // an untied character: 一 reads ㄧㄠ at -9 (t -8 in the lexicon), so its tied sandhi readings are left to the existing rule
        let (lex, rd) = mk("ㄧ 一 -1.0\nㄧˊ 一 -1.0\nㄧㄠ 一 -9.0\nㄧ-x 一戊 -1.0\nㄧˊ-x 一戊 -5.0\nㄧㄠ-x 一戊 -9.0\n");
        close(rd.logp(&lex, "ㄧˊ", "一").unwrap(), 0.0);
        close(rd.logp(&lex, "ㄧㄠ", "一").unwrap(), -8.0);
    }

    /// Without `with_mass` the table is the one before the rule, and the exemptions are read first: an exempt pair does not make a character untied.
    #[test]
    fn the_rule_follows_the_exemptions() {
        // 甲's b is -3.0 below a: not tied until it is exempt, and then the masses decide (c: m 0 against a's 10^-1: about -8)
        let base = "a 甲 -1.0\nb 甲 -4.0\nc 甲 -1.0\na-x 甲戊 -1.0\n";
        let rd = ReadingDecode::new(&Lexicon::parse(base).unwrap(), base);
        let lex = Lexicon::parse(base).unwrap();
        close(rd.logp(&lex, "c", "甲").unwrap(), 0.0);
        let (lex, rd) = built(base, None, "");
        close(rd.logp(&lex, "c", "甲").unwrap(), 0.0);
        close(rd.logp(&lex, "b", "甲").unwrap(), -3.0);
        let (lex, rd) = built(base, None, "b\t甲\n");
        assert!(rd.logp(&lex, "c", "甲").unwrap() < -7.9);
        close(rd.logp(&lex, "b", "甲").unwrap(), 0.0);
        close(rd.logp(&lex, "a", "甲").unwrap(), 0.0);
    }

    /// Rows in first-occurrence order at their largest score, from lists that grow several times and from lists that never do.
    #[test]
    fn multi_rows_keep_the_first_place_and_the_largest_score() {
        let mut text = String::new();
        let mut expected: Vec<(String, String, f64)> = Vec::new();
        let mut at: HashMap<(String, String), usize> = HashMap::new();
        let mut add = |r: String, w: String, s: f64| {
            text.push_str(&format!("{r} {w} {s}\n"));
            match at.get(&(r.clone(), w.clone())) {
                Some(&i) => expected[i].2 = expected[i].2.max(s),
                None => {
                    at.insert((r.clone(), w.clone()), expected.len());
                    expected.push((r, w, s));
                }
            }
        };
        let han = |i: usize| char::from_u32(0x4E00 + i as u32).unwrap();
        for i in 0..5000usize {
            add(format!("s{i}-b"), format!("甲{}", han(i % 1000)), -((i % 97) as f64) * 0.1 - 1.0);
            // An earlier row again, now higher, now lower.
            if i % 17 == 0 {
                add(format!("s{}-b", i / 2), format!("甲{}", han(i / 2 % 1000)), if i % 34 == 0 { -0.25 } else { -99.0 });
            }
            // The same reading with another word, and the same word under another reading.
            if i % 29 == 0 {
                add(format!("s{i}-b"), format!("甲{}", han(i % 1000 + 1)), -3.0);
                add(format!("s{i}-c"), format!("甲{}", han(i % 1000)), -4.0);
            }
        }
        text.push_str("s1-b 乙丙 -1\n# s2-b 甲丙 -1\n_ 甲丙 -1\ns3 甲丙 -1\ns4-b 甲丙 x\ns5-b 甲丙 -1 -1\ns6 甲 -1\n");
        for rows in [4, 64, 1 << 14] {
            GROWN.with(|g| g.set(0));
            let got = MultiRows::read(text.as_bytes(), |c| c == '甲', rows).unwrap();
            assert_eq!(got.iter().count(), expected.len(), "{rows}");
            assert_eq!(GROWN.with(|g| g.get()) > 0, rows < expected.len(), "{rows}");
            for (a, b) in got.iter().zip(&expected) {
                assert_eq!((a.0, a.1, a.2.to_bits()), (b.0.as_str(), b.1.as_str(), b.2.to_bits()), "{rows}");
            }
        }
    }

    /// Few readings and words in lists that start small, so that rows with the same reading or the same word share a slot's run: each is found by both.
    #[test]
    fn multi_rows_tell_rows_apart_by_reading_and_word() {
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut below = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 20) % n
        };
        for round in 0..500 {
            let (mut text, mut expected) = (String::new(), Vec::<(String, String, f64)>::new());
            for _ in 0..1 + below(60) {
                let reading = format!("{}-{}", ["a", "b", "ab"][below(3) as usize], ["a", "b", "ba"][below(3) as usize]);
                let word: String = (0..2).map(|_| ['甲', '乙', '丙'][below(3) as usize]).collect();
                let score = -(below(8) as f64) / 2.0;
                text.push_str(&format!("{reading} {word} {score}\n"));
                match expected.iter_mut().find(|e| e.0 == reading && e.1 == word) {
                    Some(e) => e.2 = e.2.max(score),
                    None => expected.push((reading, word, score)),
                }
            }
            let got = MultiRows::read(text.as_bytes(), |_| true, 1 << (round % 4)).unwrap();
            let got: Vec<(String, String, f64)> = got.iter().map(|(r, w, s)| (r.into(), w.into(), s)).collect();
            assert_eq!(got, expected, "round {round}");
        }
    }

    /// Everything two tables hold, the values as bits.
    fn parts(rd: &ReadingDecode) -> (Vec<((u32, char), u64)>, Vec<((u32, char), u64)>, Vec<(u32, u64)>, Option<u64>, String) {
        let pairs = |m: &HashMap<(u32, char), f64>| {
            let mut v: Vec<_> = m.iter().map(|(k, t)| (*k, t.to_bits())).collect();
            v.sort_unstable();
            v
        };
        let mut norm: Vec<_> = rd.norm.iter().map(|(k, t)| (*k, t.to_bits())).collect();
        norm.sort_unstable();
        (pairs(&rd.floor_mc), pairs(&rd.mass), norm, rd.no_count.map(f64::to_bits), rd.tag())
    }

    /// LOAD-HEAP-1: on the shipped data, without a pack, with the default packs, with all of them and with three other sets, the table is the one the build
    /// before gave, value by value.
    #[test]
    fn the_flat_build_gives_the_table_of_the_build_before_on_the_shipped_data() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("data");
        let (dir, packs) = (root.join("lexicon"), root.join("packs"));
        let text = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
        let (base, exempt) = (text("bopomola-data.txt"), text(crate::engine::READING_EXEMPT_FILE));
        for mask in [0, 29, crate::engine::PACK_ALL, 0b10_0110, 0b1_0101_0010, 0b1000_1001] {
            let lex = crate::engine::load_lexicon_packs(&dir, Some((&packs, mask))).unwrap().0;
            GROWN.with(|g| g.set(0));
            let (new, old) = (parts(&crate::engine::load_reading_decode(&lex, &dir).unwrap()), parts(&oracle::built(&lex, &base, &exempt)));
            assert_eq!(GROWN.with(|g| g.get()), 0, "mask {mask}: the lists are made for the shipped file");
            assert!(new.0.len() > 400 && new.1.len() > 20 && new.2.len() > 40, "mask {mask}: {} {} {}", new.0.len(), new.1.len(), new.2.len());
            assert!(new == old, "mask {mask}");
        }
    }

    /// The same on 200 random small lexicons: repeated rows, equal scores, scores at `LEX_FLOOR`, scores whose power of ten is 0 or infinite, characters
    /// with several readings, an overlay, exempted pairs, both line ends.
    #[test]
    fn the_flat_build_gives_the_table_of_the_build_before_on_random_small_lexicons() {
        const SYLS: [&str; 9] = ["ㄅㄚ", "ㄅㄚˇ", "ㄅㄚ˙", "ㄇㄚ", "ㄏㄤˊ", "ㄒㄧㄥˊ", "ㄒㄧㄥˋ", "ㄧˊ", "ㄧ"];
        const CHARS: [&str; 7] = ["一", "行", "把", "巴", "吧", "馬", "長"];
        const SCORES: [&str; 12] = ["-6.8", "-6.8", "-8.1", "-8.1", "-8.1", "-1.0", "-2.5", "-3.25", "-4.0", "-330", "-400.5", "309"];
        let mut seed = 0x10ad_4ea9_u64;
        let mut draw = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let (mut floor, mut mass, mut norm) = (0, 0, 0);
        for round in 0..200 {
            let end = ["\n", "\r\n"][round % 2];
            let mut base = String::new();
            for _ in 0..8 + draw(60) {
                let n = [1, 1, 2, 2, 3][draw(5)];
                let (r, w): (Vec<_>, Vec<_>) = (0..n).map(|_| (SYLS[draw(9)], CHARS[draw(7)])).unzip();
                base.push_str(&format!("{} {} {}{end}", r.join("-"), w.concat(), SCORES[draw(12)]));
            }
            // An overlay row, unless the base has it (that is no lexicon).
            let extra = SYLS[draw(9)];
            let free = round % 3 == 0 && !base.lines().any(|l| l.starts_with(&format!("{extra} 長 ")));
            let overlay = free.then(|| format!("{extra}\t長\t-6.8\tmanual\n"));
            let exempt = format!("{}\t{}\n", SYLS[draw(9)], CHARS[draw(7)]);
            let (lex, rd) = built(&base, overlay.as_deref(), &exempt);
            let (new, old) = (parts(&rd), parts(&oracle::built(&lex, &base, &exempt)));
            assert_eq!(new, old, "round {round}:\n{base}{overlay:?} {exempt}");
            (floor, mass, norm) = (floor + new.0.len(), mass + new.1.len(), norm + new.2.len());
        }
        println!("{floor} floor values, {mass} mass values, {norm} syllables");
        assert!(floor > 200 && mass > 20 && norm > 20, "{floor} {mass} {norm}: the draws reach every table");
    }
}
