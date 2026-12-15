//! What a recording says, set against what it should say, by text (w257).
//!
//! The checks on an edit used to ask "is the word the read put here heard
//! here?": the read's times chose what to expect, so a word the read timed
//! wrong was expected in the wrong place and the check agreed with the read
//! that made the cut. Here the words heard in a fresh decode of the rendered
//! audio (their own times, from that decode) are aligned with the words the
//! edit means to keep, in order, by their spoken letters. Where the two
//! disagree is found from the text alone; the read's times serve only to
//! break ties between repeats of the same words.
use crate::{pipeline::Word, spoken::spoken};
use serde::Serialize;
use std::collections::HashMap;

/// A word the edit means to play, with where the edit's read puts it (in
/// the heard words' clock): a hint between repeated words, never a test.
#[derive(Clone, Debug)]
pub struct Meant {
    pub text: String,
    pub at: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Meant words that are not heard at all.
    Missing,
    /// A meant word heard only in part (its head or tail gone).
    Clipped,
    /// Meant words heard as other words.
    Garbled,
    /// Words heard that the edit doesn't mean to play.
    Extra,
    /// A meant word heard twice in a row.
    Doubled,
}

/// One place the recording and the meant words disagree.
#[derive(Clone, Debug, Serialize)]
pub struct Mismatch {
    pub kind: Kind,
    /// Indices into the meant words.
    pub meant: Vec<usize>,
    /// Indices into the heard words.
    pub heard: Vec<usize>,
    /// Where it sounds, in the heard words' clock: the heard words
    /// involved, or the hole between the words heard either side.
    pub start: f64,
    pub end: f64,
    /// The meant words and what was heard instead.
    pub said: String,
    pub instead: String,
    /// The meant word heard only in part, when one is (a clipped word in a
    /// run that disagrees as a whole).
    pub clipped: Option<usize>,
    /// At the first or last word the recording holds (a window's edge,
    /// where a word may be cut by the window, not the edit).
    pub edge: bool,
}

/// The result of setting heard words against meant words.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Diff {
    /// Per meant word: the heard word it was matched to, whole.
    pub matched: Vec<Option<usize>>,
    pub mismatches: Vec<Mismatch>,
    /// The meant words the recording covers (`window`: the stretch the
    /// heard words were aligned to; otherwise all of them).
    pub covered: (usize, usize),
}

/// A word heard as another costs more than one heard missing or extra, so
/// the words that agree line up first (an unheard head of a number is a
/// skip beside a match, not a run of substitutions shifted one word over).
const SUBSTITUTE: f64 = 1.4;
/// Each word that agrees is worth one: the alignment holding the most
/// agreeing words wins, so a window can't drop a stretch of meant words and
/// call the heard ones there extra.
const MATCH: f64 = -1.;
/// Words a speaker drops in without meaning them: heard but not written,
/// they cost little.
const HESITATIONS: &[&str] = &["uh", "um", "uhm", "umm", "ah", "er", "erm", "eh", "hmm", "mm", "mhm"];

/// Normalized once per distinct spoken token. The two spelling exceptions
/// apply to the original word, before removing apostrophes.
struct Spelling {
    letters: Vec<char>,
    alias: Option<&'static str>,
    pairs: u64,
}

impl Spelling {
    fn new(word: &str) -> Self {
        let alias = match word {
            "one" | "a" => Some("one"),
            "ok" | "okay" => Some("ok"),
            _ => None,
        };
        let letters: Vec<_> = word.chars().filter(|&c| c != '\'').collect();
        let pairs = letters.windows(2).fold(0, |bits, pair| {
            let key = pair[0] as u32 * 31 + pair[1] as u32;
            bits | 1u64 << (key % 64)
        });
        Self {
            letters,
            alias,
            pairs,
        }
    }

    fn agrees(&self, other: &Self, loose: bool, row: &mut Vec<usize>) -> bool {
        if self.letters == other.letters || self.alias.is_some() && self.alias == other.alias {
            return true;
        }
        if !loose {
            return false;
        }
        let (a, b) = (&self.letters, &other.letters);
        let limit = a.len().min(b.len()) / 4;
        // One edit removes at most two adjacent letter pairs and adds at
        // most two. Hash collisions only reduce this lower bound.
        if limit == 0
            || a.len().abs_diff(b.len()) > limit
            || (self.pairs & !other.pairs).count_ones() as usize > 2 * limit
            || (other.pairs & !self.pairs).count_ones() as usize > 2 * limit
        {
            return false;
        }
        if limit == 1 {
            return one_edit(a, b);
        }
        row.clear();
        row.extend(0..=b.len());
        for (i, ca) in a.iter().enumerate() {
            let mut prev = row[0];
            row[0] = i + 1;
            let mut best = row[0];
            for (j, cb) in b.iter().enumerate() {
                let next = (row[j + 1] + 1)
                    .min(row[j] + 1)
                    .min(prev + usize::from(ca != cb));
                prev = row[j + 1];
                row[j + 1] = next;
                best = best.min(next);
            }
            if best > limit {
                return false;
            }
        }
        row[b.len()] <= limit
    }
}

fn one_edit<T: Eq>(a: &[T], b: &[T]) -> bool {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    if short.len() < 4 || long.len() - short.len() > 1 {
        return false;
    }
    let Some(i) = long.iter().zip(short).position(|(x, y)| x != y) else {
        return true;
    };
    long[i + 1..] == short[i + usize::from(long.len() == short.len())..]
}

/// OCR accepts one differing letter in a word of at least four letters.
pub fn same_printed_word(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.is_ascii() && b.is_ascii() {
        return one_edit(a.as_bytes(), b.as_bytes());
    }
    let (a, b): (Vec<_>, Vec<_>) = (a.chars().collect(), b.chars().collect());
    one_edit(&a, &b)
}

/// Spoken tokens agree without apostrophes or for common variants. Letter
/// decoders may miss one character in four, a speech model must agree exactly.
pub fn same_as(a: &str, b: &str, loose: bool) -> bool {
    a == b || Spelling::new(a).agrees(&Spelling::new(b), loose, &mut vec![])
}
/// [`same_as`], loose.
pub fn same(a: &str, b: &str) -> bool {
    same_as(a, b, true)
}

struct Token {
    text: String,
    word: usize,
    at: f64,
    end: f64,
}
/// Informal spellings a speech model writes for the words a script spells
/// out ("gonna" for "going to"): compared as the words they stand for.
const INFORMAL: &[(&str, &[&str])] = &[
    ("gonna", &["going", "to"]),
    ("wanna", &["want", "to"]),
    ("gotta", &["got", "to"]),
    ("kinda", &["kind", "of"]),
    ("sorta", &["sort", "of"]),
    ("lemme", &["let", "me"]),
    ("gimme", &["give", "me"]),
    ("dunno", &["don't", "know"]),
    ("cause", &["because"]),
    ("cuz", &["because"]),
    ("alright", &["all", "right"]),
];
/// A word's spoken tokens, informal spellings spelled out.
fn said(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    for token in spoken(text) {
        if let Some((_, full)) = INFORMAL.iter().find(|(word, _)| *word == token) {
            result.extend(full.iter().map(|word| (*word).to_owned()));
        } else {
            result.push(token);
        }
    }
    result
}
fn tokens_of_meant(meant: &[Meant]) -> Vec<Token> {
    let mut out = vec![];
    for (i, m) in meant.iter().enumerate() {
        for t in said(&m.text) {
            out.push(Token { text: t, word: i, at: m.at, end: m.at });
        }
    }
    out
}
fn tokens_of_heard(heard: &[Word]) -> Vec<Token> {
    let mut out = vec![];
    for (i, w) in heard.iter().enumerate() {
        let words = said(&w.text);
        let n = words.len().max(1) as f64;
        let step = (w.end - w.start).max(0.) / n;
        for (k, t) in words.into_iter().enumerate() {
            let at = w.start + step * k as f64;
            out.push(Token { text: t, word: i, at, end: at + step });
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Match,
    Sub,
    /// A meant token not heard.
    Skip,
    /// A heard token not meant.
    Extra,
}

type Step = (Op, Option<usize>, Option<usize>);

fn extra_cost(token: &Token) -> f64 {
    if HESITATIONS.contains(&token.text.as_str()) {
        0.3
    } else {
        1.
    }
}

fn timing_penalty(expected: &Token, actual: &Token) -> f64 {
    (expected.at - actual.at).abs().min(60.) * 1e-4
}

/// The matched window in the script and the path through both token lists.
fn alignment(e: &[Token], h: &[Token], window: bool, loose: bool) -> (usize, usize, Vec<Step>) {
    let (n, m) = (e.len(), h.len());
    // Any other path loses at least one match. When the total timing
    // penalty costs less than that, the diagonal is strictly optimal.
    if n == m
        && e.iter().zip(h).all(|(a, b)| a.text == b.text)
        && e.iter()
            .zip(h)
            .map(|(a, b)| timing_penalty(a, b))
            .sum::<f64>()
            < -MATCH
    {
        return (
            0,
            n,
            (0..n).map(|i| (Op::Match, Some(i), Some(i))).collect(),
        );
    }

    // Compare each distinct spelling pair once, even when the same words
    // occur at many positions. Only the timing penalty depends on position.
    let mut vocabulary = HashMap::new();
    let mut spellings = Vec::new();
    let mut columns = Vec::with_capacity(m);
    let mut cost = Vec::with_capacity(m + 1);
    cost.push(0.);
    for token in h {
        let text = token.text.as_str();
        let id = *vocabulary.entry(text).or_insert_with(|| {
            spellings.push(Spelling::new(text));
            spellings.len() - 1
        });
        let extra = extra_cost(token);
        cost.push(cost[columns.len()] + extra);
        columns.push((id, extra));
    }
    let mut comparisons = HashMap::new();
    let mut row = Vec::new();
    let mut back = Vec::with_capacity(n * m);
    let (mut best_end, mut best_cost) = (0, cost[m]);
    for (i, expected) in e.iter().enumerate() {
        let matches = comparisons
            .entry(expected.text.as_str())
            .or_insert_with(|| {
                let word = Spelling::new(&expected.text);
                spellings
                    .iter()
                    .map(|text| word.agrees(text, loose, &mut row))
                    .collect::<Vec<_>>()
            });
        // A window can start and end only between whole meant words.
        let mut diagonal = cost[0];
        let boundary = window && (i + 1 == n || expected.word != e[i + 1].word);
        cost[0] = if boundary { 0. } else { (i + 1) as f64 };
        for (j, actual) in h.iter().enumerate() {
            let (id, extra_cost) = columns[j];
            let same_word = matches[id];
            let near = timing_penalty(expected, actual);
            let diag = diagonal + if same_word { MATCH } else { SUBSTITUTE } + near;
            let skip = cost[j + 1] + 1.;
            let extra = cost[j] + extra_cost;
            // Only the path needs the full grid. Save the old diagonal before
            // overwriting this column with the new row's cost.
            diagonal = cost[j + 1];
            let (best, op) = if diag <= skip && diag <= extra {
                (diag, if same_word { Op::Match } else { Op::Sub })
            } else if skip <= extra {
                (skip, Op::Skip)
            } else {
                (extra, Op::Extra)
            };
            cost[j + 1] = best;
            back.push(op);
        }
        if boundary && cost[m].total_cmp(&best_cost).is_lt() {
            (best_end, best_cost) = (i + 1, cost[m]);
        }
    }
    let mut i = if window { best_end } else { n };
    let mut j = m;
    let last = i;
    let mut ops = Vec::with_capacity(n.max(m));
    while j > 0 || (!window && i > 0) {
        let op = match (i, j) {
            (0, _) => Op::Extra,
            (_, 0) => Op::Skip,
            _ => back[(i - 1) * m + j - 1],
        };
        let expected = (op != Op::Extra).then(|| {
            i -= 1;
            i
        });
        let actual = (op != Op::Skip).then(|| {
            j -= 1;
            j
        });
        ops.push((op, expected, actual));
    }
    ops.reverse();
    (i, last, ops)
}

/// Sets `heard` (a fresh decode of the recording) against `meant` (what the
/// edit should say there, in order). `window`: the recording is a stretch of
/// the edit, so it may start and end anywhere in the meant words (their
/// unheard head and tail are free); otherwise it is all of them.
pub fn diff(meant: &[Meant], heard: &[Word], window: bool) -> Diff {
    diff_with(meant, heard, window, false)
}
/// [`diff`] for a letter decoder's words (`loose`: a spelling one letter in
/// four off is the same word).
pub fn diff_with(meant: &[Meant], heard: &[Word], window: bool, loose: bool) -> Diff {
    let e = tokens_of_meant(meant);
    let h = tokens_of_heard(heard);
    let (n, m) = (e.len(), h.len());
    let mut out = Diff { matched: vec![None; meant.len()], mismatches: vec![], covered: (0, meant.len()) };
    if n == 0 && m == 0 {
        return out;
    }
    let (first, last, ops) = alignment(&e, &h, window, loose);
    let word_of = |t: Option<usize>| t.map(|t| e[t].word);
    out.covered = if e.is_empty() {
        (0, 0)
    } else {
        (e[first.min(n.saturating_sub(1))].word, word_of(last.checked_sub(1)).map_or(0, |w| w + 1))
    };
    // A meant word is heard whole when every one of its tokens matched.
    let mut tokens_in = vec![0usize; meant.len()];
    let mut matched_in = vec![0usize; meant.len()];
    let mut heard_by: Vec<Option<usize>> = vec![None; meant.len()];
    for t in &e {
        tokens_in[t.word] += 1;
    }
    for (op, a, b) in &ops {
        if *op == Op::Match
            && let (Some(a), Some(b)) = (a, b)
        {
            matched_in[e[*a].word] += 1;
            heard_by[e[*a].word].get_or_insert(h[*b].word);
        }
    }
    for k in 0..meant.len() {
        if tokens_in[k] > 0 && matched_in[k] == tokens_in[k] {
            out.matched[k] = heard_by[k];
        }
    }
    let whole = |k: usize| tokens_in[k] == 0 || matched_in[k] == tokens_in[k];
    let bad = |o: &Step| match o.0 {
        Op::Match => o.1.is_some_and(|a| !whole(e[a].word)),
        Op::Extra => o.2.is_some_and(|b| extra_cost(&h[b]) >= 1.),
        _ => true,
    };
    let (first_heard, last_heard) = (0, m.saturating_sub(1));
    let mut k = 0;
    while k < ops.len() {
        if !bad(&ops[k]) {
            k += 1;
            continue;
        }
        let mut end = k;
        while end + 1 < ops.len() && bad(&ops[end + 1]) {
            end += 1;
        }
        let run = &ops[k..=end];
        let mut meant_words: Vec<usize> = run.iter().filter_map(|o| word_of(o.1)).filter(|&x| !whole(x)).collect();
        meant_words.dedup();
        let mut heard_tokens: Vec<usize> = run.iter().filter(|o| o.0 != Op::Match).filter_map(|o| o.2).collect();
        heard_tokens.dedup();
        let mut heard_words: Vec<usize> = heard_tokens.iter().map(|&t| h[t].word).collect();
        heard_words.dedup();
        let clipped = meant_words.iter().copied().find(|&x| matched_in[x] > 0);
        let partial = clipped.is_some();
        // Heard twice: an extra word the same as the meant word beside it.
        let beside: Vec<usize> = [ops[..k].iter().rev().find_map(|o| word_of(o.1)), ops[end + 1..].iter().find_map(|o| word_of(o.1))]
            .into_iter()
            .flatten()
            .collect();
        let doubled = meant_words.is_empty()
            && !heard_words.is_empty()
            && heard_words.iter().all(|&hw| {
                beside.iter().any(|&mw| {
                    let a = spoken(&meant[mw].text).concat();
                    let b = spoken(&heard[hw].text).concat();
                    !a.is_empty() && same_as(&a, &b, loose)
                })
            });
        let kind = if meant_words.is_empty() {
            if doubled { Kind::Doubled } else { Kind::Extra }
        } else if partial {
            Kind::Clipped
        } else if heard_words.is_empty() {
            Kind::Missing
        } else {
            Kind::Garbled
        };
        // Where: the heard tokens of the run, else the hole between the
        // heard tokens either side.
        let (start, finish) = match (heard_tokens.first(), heard_tokens.last()) {
            (Some(&a), Some(&b)) => (h[a].at, h[b].end),
            _ => {
                let before = ops[..k].iter().rev().find_map(|o| o.2).map(|t| h[t].end);
                let after = ops[end + 1..].iter().find_map(|o| o.2).map(|t| h[t].at);
                let b = before.or(after).unwrap_or(0.);
                let a = after.or(before).unwrap_or(0.);
                (b.min(a), a.max(b))
            }
        };
        let touches = |t: usize| t == first_heard || t == last_heard;
        let edge = m == 0
            || run.iter().filter_map(|o| o.2).any(touches)
            || ops[..k].iter().all(|o| o.2.is_none())
            || ops[end + 1..].iter().all(|o| o.2.is_none());
        let said = meant_words.iter().map(|&x| meant[x].text.trim()).collect::<Vec<_>>().join(" ");
        let instead = heard_words.iter().map(|&x| heard[x].text.trim()).collect::<Vec<_>>().join(" ");
        out.mismatches.push(Mismatch {
            kind,
            meant: meant_words,
            heard: heard_words,
            start,
            end: finish,
            said,
            instead,
            clipped,
            edge,
        });
        k = end + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn meant(text: &str, from: f64) -> Vec<Meant> {
        text.split_whitespace().enumerate().map(|(i, t)| Meant { text: t.into(), at: from + 0.3 * i as f64 }).collect()
    }
    fn heard(text: &str, from: f64) -> Vec<Word> {
        text.split_whitespace()
            .enumerate()
            .map(|(i, t)| Word { text: t.into(), start: from + 0.3 * i as f64, end: from + 0.3 * i as f64 + 0.25, confidence: None })
            .collect()
    }
    #[test]
    fn spelling_tolerance_keeps_aliases_apostrophes_and_unicode_distinct() {
        assert!(same_as("one", "a", false));
        assert!(same_as("o'ne", "one", false));
        assert!(!same_as("o'ne", "a", false));
        assert!(!same_as("million", "billion", false));
        assert!(same_as("million", "billion", true));
        assert!(same_as("caféine", "cafeine", true));
        assert!(same_as("abcdefgh", "abxdefghy", true));
        assert!(!same_as("abcdefgh", "abxdyfghz", true));
        assert!(!same_printed_word("abcdefgh", "abxdefghy"));
    }

    #[test]
    fn a_window_prefers_the_nearest_repeat_and_breaks_ties_at_the_first_start() {
        let mut script = meant("planet planet", 0.);
        let read = heard("planet", 4.);
        script[1].at = 4.;
        let aligned = diff(&script, &read, true);
        assert_eq!(aligned.matched, [None, Some(0)]);
        script[0].at = 4.;
        assert_eq!(diff(&script, &read, true).matched, [Some(0), None]);
    }

    #[test]
    fn even_identical_scripts_can_line_up_better_one_word_apart() {
        let text = "hello ".repeat(400);
        let mut script = meant(&text, 0.);
        let mut read = heard(&text, 0.);
        for (i, (expected, actual)) in script.iter_mut().zip(&mut read).enumerate() {
            expected.at = i as f64 * 60.;
            actual.start = expected.at - 60.;
            actual.end = actual.start + 0.3;
        }
        let aligned = diff(&script, &read, true);
        assert_eq!(aligned.covered, (0, 399));
        assert_eq!(aligned.matched[0], Some(1));
        assert_eq!(aligned.matched[399], None);
    }

    #[test]
    fn the_same_words_agree_however_they_are_written() {
        let d = diff(&meant("150,000 views, 1 million views.", 0.), &heard("one hundred fifty thousand views one million views", 0.), false);
        assert!(d.mismatches.is_empty(), "{:?}", d.mismatches);
        assert!(d.matched.iter().all(Option::is_some));
        // A letter decoder's near spelling, and "a hundred and fifty".
        let d = diff_with(&meant("I'm the king of editing. 150,000", 0.), &heard("im the king of editin a hundred and fifty thousand", 0.), false, true);
        assert!(d.mismatches.iter().all(|m| m.kind == Kind::Extra && m.instead == "and"), "{:?}", d.mismatches);
    }
    #[test]
    fn a_clipped_number_is_found_by_its_letters_not_its_times() {
        // The five-tips cut: "150,000" lost its head; the read's times
        // put it a second away, which changes nothing.
        let d = diff(&meant("editing. 150,000 views, 1 million views,", 5.), &heard("editing eighty thousand views one million views", 0.), false);
        assert_eq!(d.mismatches.len(), 1, "{:?}", d.mismatches);
        let m = &d.mismatches[0];
        assert_eq!(m.kind, Kind::Clipped);
        assert_eq!(m.said, "150,000");
        assert_eq!(m.instead, "eighty");
        assert!((m.start - 0.3).abs() < 1e-9, "{}", m.start);
    }
    #[test]
    fn missing_doubled_and_garbled_words() {
        let d = diff(&meant("I know what you might think", 0.), &heard("I know you might think", 0.), false);
        assert_eq!(d.mismatches.len(), 1);
        assert_eq!((d.mismatches[0].kind, d.mismatches[0].said.as_str()), (Kind::Missing, "what"));
        // The hole sits between "know" and "you".
        assert!(d.mismatches[0].start >= 0.55 && d.mismatches[0].end <= 0.61, "{:?}", d.mismatches[0]);
        let d = diff(&meant("and then we left", 0.), &heard("and and then we left", 0.), false);
        assert_eq!(d.mismatches.len(), 1);
        assert_eq!(d.mismatches[0].kind, Kind::Doubled);
        let d = diff(&meant("bro's been doing this", 0.), &heard("bro's bean coding this", 0.), false);
        assert_eq!(d.mismatches.len(), 1, "{:?}", d.mismatches);
        assert_eq!(d.mismatches[0].kind, Kind::Garbled);
        // A hesitation the edit kept unwritten costs nothing.
        let d = diff(&meant("so we went", 0.), &heard("so um we went", 0.), false);
        assert!(d.mismatches.is_empty(), "{:?}", d.mismatches);
        // An informal spelling is the words it stands for.
        let d = diff(&meant("we are going to win", 0.), &heard("we are gonna win", 0.), false);
        assert!(d.mismatches.is_empty(), "{:?}", d.mismatches);
    }
    #[test]
    fn a_window_finds_its_place_among_the_meant_words() {
        let all = meant("one two three four five six seven eight nine ten", 0.);
        let d = diff(&all, &heard("four five six", 0.9), true);
        assert!(d.mismatches.is_empty(), "{:?}", d.mismatches);
        assert_eq!(d.covered, (3, 6));
        // A word lost inside the window, and one cut at its edge.
        let d = diff(&all, &heard("thr four six seven", 0.6), true);
        let kinds: Vec<(Kind, bool, &str)> = d.mismatches.iter().map(|m| (m.kind, m.edge, m.said.as_str())).collect();
        assert!(kinds.contains(&(Kind::Missing, false, "five")), "{kinds:?}");
        // Repeats: the read's place breaks the tie.
        let rep = meant("views one views two views", 0.);
        let d = diff(&rep, &heard("views two", 0.9), true);
        assert_eq!(d.covered, (2, 4));
    }
}
