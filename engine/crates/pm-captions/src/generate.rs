//! Captions from speech (today's `captions/time-map.ts` and `segment.ts`):
//! transcript words in source seconds are placed on the composition through a
//! clip's timing, then grouped into readable cues. Pure: the caller supplies
//! the clip's `composition time → source time` samples and new cue IDs.
use crate::{CaptionCue, CaptionWord, MIN_CUE_DURATION, display_length, join_words};

/// A clip's composition timing: `from`/`dur` in composition seconds and the
/// source time it shows at evenly spaced composition times from `from` to
/// `from + dur` (two samples for a constant-rate clip).
#[derive(Clone, Debug, PartialEq)]
pub struct ClipTiming {
    pub from: f64,
    pub dur: f64,
    pub samples: Vec<f64>,
}
impl ClipTiming {
    /// Constant-rate clips, the common case (`linearClip`).
    pub fn linear(from: f64, dur: f64, trim: f64, speed: f64) -> Self {
        Self {
            from,
            dur,
            samples: vec![trim, dur * speed + trim],
        }
    }
    /// Map source intervals to their first appearances. Reuse the lookup
    /// across all segments and words in a transcript.
    pub fn source_mapper(&self) -> impl Fn(f64, f64) -> Option<(f64, f64)> + '_ {
        let samples = &self.samples;
        // A continuous timing curve has visited every source time between its
        // running extremes. The first prefix covering a word edge therefore ends
        // at the first segment to show it, even when playback doubles back.
        let forward = samples.is_sorted();
        let reverse = !forward && samples.is_sorted_by(|a, b| a >= b);
        let mut bounds = Vec::new();
        let (lo, hi) = if samples.len() < 2 {
            (f64::INFINITY, f64::NEG_INFINITY)
        } else if forward {
            (samples[0], samples[samples.len() - 1])
        } else if reverse {
            (samples[samples.len() - 1], samples[0])
        } else {
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            bounds.reserve(samples.len());
            for &sample in samples {
                lo = lo.min(sample);
                hi = hi.max(sample);
                bounds.push((lo, hi));
            }
            (lo, hi)
        };
        let continuous = bounds.is_empty() || samples.iter().all(|s| s.is_finite());
        let steps = samples.len().saturating_sub(1);
        let time = move |i| self.from + self.dur * i as f64 / steps as f64;
        let first_crossing = move |s: f64| {
            let i = if forward {
                samples[1..].partition_point(|&v| v < s)
            } else if reverse {
                samples[1..].partition_point(|&v| v > s)
            } else if continuous {
                bounds[1..].partition_point(|&(a, b)| s < a || s > b)
            } else {
                samples
                    .windows(2)
                    .position(|v| s >= v[0].min(v[1]) && s <= v[0].max(v[1]))?
            };
            let next = *samples.get(i + 1)?;
            Some(at([time(i), time(i + 1), samples[i], next], s))
        };
        let (start, end) = (self.from, self.from + self.dur);
        move |a: f64, b: f64| {
            if steps == 0 || !(b >= lo && a <= hi) {
                return None;
            }
            let ta = first_crossing(a.max(lo))?;
            let tb = first_crossing(b.min(hi))?;
            let (a, b) = (start.max(ta.min(tb)), end.min(ta.max(tb)));
            (b >= a).then_some((a, b))
        }
    }
    /// The source span the clip shows, to transcribe only what is used.
    pub fn visible_source_range(&self) -> [f64; 2] {
        let (lo, hi) = self
            .samples
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), s| {
                (lo.min(*s), hi.max(*s))
            });
        if lo > hi {
            return [0., 0.];
        }
        [lo.max(0.), hi.max(0.)]
    }
}
fn at([t0, t1, s0, s1]: [f64; 4], s: f64) -> f64 {
    let span = s1 - s0;
    if span.abs() < 1e-9 {
        t0
    } else {
        t0 + (s - s0) / span * (t1 - t0)
    }
}
/// Words in composition time, in order. A word the clip shows more than once
/// (a remap that loops back) is placed at its first appearance; words cut by
/// the clip's edges are clipped to them and words it never shows are dropped.
pub fn map_words_to_composition(words: &[CaptionWord], clip: &ClipTiming) -> Vec<CaptionWord> {
    if words.is_empty() {
        return vec![];
    }
    let map = clip.source_mapper();
    let mut out: Vec<CaptionWord> = words
        .iter()
        .filter_map(|w| {
            let (start, end) = map(w.start, w.end)?;
            Some(CaptionWord {
                text: w.text.clone(),
                start,
                end,
            })
        })
        .collect();
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out
}

/// Readable-cue rules (`DEFAULT_SEGMENT_OPTIONS`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SegmentOptions {
    pub max_chars_per_line: usize,
    pub max_lines: usize,
    /// Seconds a cue may stay on screen.
    pub max_duration: f64,
    /// Seconds of silence that always start a new cue.
    pub pause: f64,
    /// Seconds a cue lingers after its last word when nothing follows.
    pub linger: f64,
    /// Shortest cue; short cues extend into the following gap.
    pub min_duration: f64,
    /// Most words a cue shows (0: no limit): reels show 1–4 at a time.
    pub max_words: usize,
}
impl Default for SegmentOptions {
    fn default() -> Self {
        Self {
            max_chars_per_line: 42,
            max_lines: 2,
            max_duration: 6.,
            pause: 0.7,
            linger: 0.4,
            min_duration: 0.8,
            max_words: 0,
        }
    }
}
const CLOSERS: &[char] = &['"', '\'', '”', '’', ')', ']'];
fn ends_with_any(text: &str, marks: &[char]) -> bool {
    text.trim_end_matches(CLOSERS)
        .chars()
        .next_back()
        .is_some_and(|c| marks.contains(&c))
}
fn sentence_end(text: &str) -> bool {
    ends_with_any(text, &['.', '!', '?', '…', '。', '！', '？'])
}
fn clause_end(text: &str) -> bool {
    ends_with_any(text, &[',', ';', ':', '—', '–', '、', '，', '；', '：'])
}
fn text_of(words: &[CaptionWord]) -> String {
    join_words(words.iter().map(|w| w.text.as_str()))
}
/// The words as they play, each sentence starting on a capital: a word that
/// follows a sentence's end (or opens the edit) and starts in lower case is
/// capitalised, so a cut that took a sentence's first words leaves "What do
/// you", not "what do you" (w238). Sentence ends inside quotes count.
pub fn capitalize_sentence_starts(words: &mut [CaptionWord]) {
    let mut starts = true;
    for w in words.iter_mut() {
        let trimmed = w
            .text
            .trim_start_matches(['"', '\'', '“', '‘', '(', '[', '¿', '¡']);
        if starts
            && let Some(first) = trimmed.chars().next()
            && first.is_lowercase()
        {
            let at = w.text.len() - trimmed.len();
            let upper: String = first.to_uppercase().collect();
            w.text = format!("{}{}{}", &w.text[..at], upper, &trimmed[first.len_utf8()..]);
        }
        if !w.text.trim().is_empty() {
            let bare = w.text.trim_end_matches(['"', '\'', '”', '’', ')', ']']);
            starts = sentence_end(bare);
        }
    }
}
/// What was said, with the transcript's mishearings corrected: each key (a
/// word or a phrase, matched case- and punctuation-insensitively) becomes its
/// value, a phrase one word spanning the words it replaced. Punctuation the
/// heard words carried stays around the replacement.
pub fn replace_words(words: &[CaptionWord], replace: &[(String, String)]) -> Vec<CaptionWord> {
    fn bare(text: &str) -> String {
        text.trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase()
    }
    let mut rules = std::collections::HashMap::new();
    for (from, to) in replace {
        let phrase: Vec<_> = from.split_whitespace().map(bare).collect();
        if !phrase.is_empty() && phrase.iter().all(|w| !w.is_empty()) {
            // Keep the author's first matching rule for each opening word.
            rules
                .entry(phrase[0].clone())
                .or_insert_with(Vec::new)
                .push((phrase, to.as_str()));
        }
    }
    if rules.is_empty() {
        return words.to_vec();
    }
    let tokens: Vec<_> = words.iter().map(|word| bare(&word.text)).collect();
    let mut out = Vec::with_capacity(words.len());
    let mut i = 0;
    'words: while i < words.len() {
        for (from, to) in rules.get(&tokens[i]).into_iter().flatten() {
            let n = from.len();
            if tokens[i..].starts_with(from) {
                let first = &words[i].text;
                let last = &words[i + n - 1].text;
                // Keep surrounding punctuation unless the replacement supplies it.
                let punctuation = |c: char| !c.is_alphanumeric();
                let lead = if to.starts_with(punctuation) {
                    ""
                } else {
                    &first[..first.len() - first.trim_start_matches(punctuation).len()]
                };
                let trail = if to.ends_with(punctuation) {
                    ""
                } else {
                    &last[last.trim_end_matches(punctuation).len()..]
                };
                // One caption word per word of the replacement, so cue
                // lengths (maxWords) still count words (w230: a 3-word
                // replacement counted as one and a cue ran to 6 words): each
                // takes the time of the word it replaces when the counts
                // match, else a share of the span by its letters.
                let parts: Vec<&str> = to.split_whitespace().collect();
                let k = parts.len().max(1);
                let (start, end) = (words[i].start, words[i + n - 1].end);
                let letters: Vec<f64> = parts
                    .iter()
                    .map(|p| p.chars().count().max(1) as f64)
                    .collect();
                let total: f64 = letters.iter().sum::<f64>().max(1.);
                let mut at = start;
                for (j, part) in parts.iter().enumerate() {
                    let (a, b) = if k == n {
                        (words[i + j].start, words[i + j].end)
                    } else {
                        let b = if j + 1 == k {
                            end
                        } else {
                            at + (end - start) * letters[j] / total
                        };
                        (at, b)
                    };
                    at = b;
                    let text = match (j == 0, j + 1 == k) {
                        (true, true) => format!("{lead}{part}{trail}"),
                        (true, false) => format!("{lead}{part}"),
                        (false, true) => format!("{part}{trail}"),
                        _ => (*part).to_owned(),
                    };
                    out.push(CaptionWord {
                        text,
                        start: a,
                        end: b,
                    });
                }
                if parts.is_empty() {
                    out.push(CaptionWord {
                        text: format!("{lead}{to}{trail}"),
                        start,
                        end,
                    });
                }
                i += n;
                continue 'words;
            }
        }
        out.push(words[i].clone());
        i += 1;
    }
    out
}
/// Cues inside a composition that ends at `end`: a cue starting past it
/// goes, and one running past it ends there (with its words).
pub fn within(mut cues: Vec<CaptionCue>, end: f64) -> Vec<CaptionCue> {
    if !(end.is_finite() && end > 0.) {
        return cues;
    }
    // To the millisecond under it: a cue read back in milliseconds never
    // reads as past the end.
    let end = (end * 1000.).floor() / 1000.;
    cues.retain(|c| c.start < end - 0.05);
    for c in &mut cues {
        c.end = c.end.min(end);
        if let Some(words) = c.words.as_mut() {
            words.retain(|w| w.start < end);
            for w in words.iter_mut() {
                w.end = w.end.min(end);
            }
        }
    }
    cues
}
/// Timed words to cues: at most two lines of about 42 characters, at most six
/// seconds on screen, a new cue after a pause or a sentence's end, and an
/// overfull cue broken at its last clause break in the back half.
pub fn segment_words(
    input: &[CaptionWord],
    options: SegmentOptions,
    make_id: &mut impl FnMut() -> String,
) -> Vec<CaptionCue> {
    segment_words_at_joins(input, options, &[], make_id)
}
/// As [`segment_words`], with the composition times where one clip cuts to
/// the next: a cue never spans a join (its words would read across a cut)
/// and never lingers past one.
pub fn segment_words_at_joins(
    input: &[CaptionWord],
    options: SegmentOptions,
    joins: &[f64],
    make_id: &mut impl FnMut() -> String,
) -> Vec<CaptionCue> {
    let mut joins: Vec<_> = joins.iter().copied().filter(|t| t.is_finite()).collect();
    joins.sort_unstable_by(f64::total_cmp);
    // The first join after t, with slack for words clipped to it.
    let join_after = |t: f64| {
        let i = joins.partition_point(|&j| j <= t + 1e-3);
        joins.get(i).copied().unwrap_or(f64::INFINITY)
    };
    let capacity = options.max_chars_per_line.max(8) * options.max_lines.max(1);
    let mut words: Vec<CaptionWord> = input
        .iter()
        .map(|w| CaptionWord {
            text: w.text.trim().to_owned(),
            start: w.start,
            end: w.end.max(w.start),
        })
        .filter(|w| !w.text.is_empty() && w.start.is_finite() && w.end.is_finite())
        .collect();
    words.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut cues = Vec::new();
    let mut current: Vec<CaptionWord> = vec![];
    let mut text = String::new();
    let mut width = 0;
    let mut emit = |group: Vec<CaptionWord>| {
        let start = group[0].start;
        let end = group[group.len() - 1].end.max(start + MIN_CUE_DURATION);
        cues.push(CaptionCue {
            id: make_id(),
            start,
            end,
            text: text_of(&group),
            words: Some(group),
        });
    };
    for word in words {
        let previous = text.len();
        crate::text::append_word(&mut text, &word.text);
        let length = width + display_length(&text[previous..]);
        let split = current.last().and_then(|last| {
            let duration = word.end - current[0].start;
            let full = current.len();
            if word.start - last.end >= options.pause
                || word.start >= join_after(last.start) - 1e-3
                || sentence_end(&last.text) && width >= 12
            {
                return Some(full);
            }
            let mut breaks = (1..full).filter(|&i| {
                let text = &current[i - 1].text;
                sentence_end(text) || clause_end(text)
            });
            if options.max_words > 0 && full >= options.max_words {
                return Some(breaks.next_back().unwrap_or(full));
            }
            // Let the final word of a sentence overfill slightly.
            if !(length > capacity || duration > options.max_duration)
                || (sentence_end(&word.text)
                    && length <= capacity + capacity / 8
                    && duration <= options.max_duration + 1.5)
            {
                return None;
            }
            // Prefer a clause boundary leaving at least 12 columns a side.
            let balanced = breaks
                .filter_map(|i| {
                    let left = display_length(&text_of(&current[..i]));
                    let shorter = left.min(width.saturating_sub(left));
                    (shorter >= 12).then_some((i, shorter))
                })
                .max_by_key(|&(_, shorter)| shorter);
            Some(balanced.map_or(full, |(i, _)| i))
        });
        if let Some(i) = split {
            let rest = current.split_off(i);
            emit(std::mem::replace(&mut current, rest));
            text.clear();
            for kept in &current {
                crate::text::append_word(&mut text, &kept.text);
            }
            crate::text::append_word(&mut text, &word.text);
            width = display_length(&text);
        } else {
            width = length;
        }
        current.push(word);
    }
    if !current.is_empty() {
        emit(current);
    }
    // Linger and the minimum duration only ever extend into free time.
    for i in 0..cues.len() {
        let next = cues.get(i + 1).map(|c| c.start);
        let limit = next
            .unwrap_or(f64::INFINITY)
            .min(join_after(cues[i].start).max(cues[i].end));
        let lingers = next.is_none_or(|n| n - cues[i].end >= options.pause);
        let wanted = (cues[i].end + if lingers { options.linger } else { 0. })
            .max(cues[i].start + options.min_duration);
        cues[i].end = cues[i].end.max(wanted.min(limit));
    }
    crate::model::normalize_owned(cues, make_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn w(text: &str, start: f64, end: f64) -> CaptionWord {
        CaptionWord {
            text: text.into(),
            start,
            end,
        }
    }
    /// w238: the first word playing after a sentence's end, or opening the
    /// edit, starts on a capital; mid-sentence words and "iPhone"-style
    /// words after a comma are left alone.
    #[test]
    fn sentence_starts_are_capitalised_after_a_cut() {
        let mut words = vec![
            w("so", 0., 0.2),
            w("right?", 0.2, 0.5),
            w("what", 0.6, 0.8),
            w("do", 0.8, 0.9),
            w("you", 0.9, 1.),
            w("think,", 1., 1.2),
            w("iPhone.\"", 1.2, 1.5),
            w("“okay", 1.6, 1.8),
            w("élan", 1.8, 2.),
        ];
        capitalize_sentence_starts(&mut words);
        let texts: Vec<&str> = words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "So",
                "right?",
                "What",
                "do",
                "you",
                "think,",
                "iPhone.\"",
                "“Okay",
                "élan"
            ]
        );
    }
    fn ids() -> impl FnMut() -> String {
        let mut n = 0;
        move || {
            n += 1;
            format!("c{n}")
        }
    }
    /// w227: a replacement with its own punctuation keeps it, not the heard
    /// word's too; cues end with the composition.
    #[test]
    fn replacement_punctuation_is_not_doubled_and_cues_end_with_the_composition() {
        let heard = [w("money", 0., 0.3), w("can.", 0.35, 0.6), w("So", 1.0, 1.2)];
        let fixed = replace_words(&heard, &[("money can.".into(), "money can't.".into())]);
        assert_eq!(
            (fixed[0].text.as_str(), fixed[1].text.as_str()),
            ("money", "can't.")
        );
        assert_eq!((fixed[1].start, fixed[1].end), (0.35, 0.6));
        let fixed = replace_words(&heard, &[("can".into(), "can't".into())]);
        assert_eq!(fixed[1].text, "can't.");
        let cues = segment_words(&heard, SegmentOptions::default(), &mut ids());
        let inside = within(cues, 1.1);
        assert!(inside.iter().all(|c| c.end <= 1.1 + 1e-9), "{inside:?}");
        assert!(inside.iter().all(|c| c.start < 1.1), "{inside:?}");
        assert!(within(inside, 0.02).is_empty());
    }
    #[test]
    fn a_trimmed_faster_clip_places_words_on_the_composition() {
        // Starts at 10 s showing source 4 s onward at 2×.
        let clip = ClipTiming::linear(10., 3., 4., 2.);
        assert_eq!(clip.visible_source_range(), [4., 10.]);
        let words = [
            w("before", 1., 2.),
            w("edge", 3.5, 4.5),
            w("in", 6., 7.),
            w("after", 11., 12.),
        ];
        let out = map_words_to_composition(&words, &clip);
        assert_eq!(out, vec![w("edge", 10., 10.25), w("in", 11., 11.5)]);
    }
    #[test]
    fn a_reversed_clip_keeps_each_word_at_its_first_appearance() {
        let clip = ClipTiming {
            from: 0.,
            dur: 4.,
            samples: vec![4., 3., 2., 1., 0.],
        };
        let out = map_words_to_composition(&[w("late", 3., 3.5), w("early", 0.5, 1.)], &clip);
        assert_eq!(out, vec![w("late", 0.5, 1.), w("early", 3., 3.5)]);
    }
    #[test]
    fn turns_and_holds_use_the_earliest_crossing_of_each_word_edge() {
        let clip = ClipTiming {
            from: 1.,
            dur: 6.,
            samples: vec![2., 2., 4., 0., 3., 3., 5.],
        };
        let words = [w("begin", 2., 3.), w("earlier", 0., 1.), w("late", 4., 5.)];
        assert_eq!(
            map_words_to_composition(&words, &clip),
            [
                w("begin", 1., 2.5),
                w("late", 3., 7.),
                w("earlier", 3.75, 4.)
            ]
        );
    }

    #[test]
    fn repeated_unsorted_joins_and_mixed_scripts_keep_the_same_cues() {
        let input = [
            w("one", 0., 0.2),
            w("二", 0.2, 0.4),
            w("three", 0.4, 0.6),
            w("四", 0.6, 0.8),
        ];
        let segment = |joins: &[f64]| {
            segment_words_at_joins(&input, SegmentOptions::default(), joins, &mut ids())
        };
        let cues = segment(&[0.4, 0.8]);
        assert_eq!(cues, segment(&[0.8, f64::NAN, 0.4, 0.4]));
        assert_eq!(
            cues.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            ["one二", "three四"]
        );
    }

    #[test]
    fn replacement_candidates_keep_author_order() {
        let words = [w("“It", 0., 0.2), w("is.”", 0.2, 0.4)];
        let mut rules = [
            ("it is".into(), "It's".into()),
            ("it".into(), "that".into()),
        ];
        assert_eq!(replace_words(&words, &rules), [w("“It's.”", 0., 0.4)]);
        rules.reverse();
        assert_eq!(
            replace_words(&words, &rules),
            [w("“that", 0., 0.2), w("is.”", 0.2, 0.4)]
        );
    }

    #[test]
    fn max_words_keeps_reel_cues_short_and_breaks_at_clauses() {
        let words: Vec<_> = "The most important thing, in your life is who you spend it with"
            .split(' ')
            .enumerate()
            .map(|(i, t)| w(t, i as f64 * 0.3, i as f64 * 0.3 + 0.25))
            .collect();
        let options = SegmentOptions {
            max_words: 3,
            ..SegmentOptions::default()
        };
        let cues = segment_words(&words, options, &mut ids());
        let texts: Vec<&str> = cues.iter().map(|c| c.text.as_str()).collect();
        assert!(
            cues.iter().all(|c| c.words.as_ref().unwrap().len() <= 3),
            "{texts:?}"
        );
        assert_eq!(texts[0], "The most important");
        assert_eq!(texts[1], "thing,", "a clause mark ends the cue");
        let all: Vec<_> = cues.iter().flat_map(|c| c.words.clone().unwrap()).collect();
        assert_eq!(all.len(), words.len());
    }
    #[test]
    fn a_cue_never_spans_or_lingers_past_a_join() {
        // Two pieces cut together at 1.0 s, words running across the join
        // with no pause: the cut starts a new cue, and the cue before it
        // stops at the join instead of lingering over the next shot.
        let words = [
            w("you", 0.2, 0.4),
            w("look", 0.45, 0.7),
            w("like", 1.02, 1.2),
            w("your", 1.25, 1.4),
        ];
        let options = SegmentOptions {
            max_words: 3,
            ..SegmentOptions::default()
        };
        let cues = segment_words_at_joins(&words, options, &[1.0], &mut ids());
        let texts: Vec<&str> = cues.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["you look", "like your"]);
        assert!(cues[0].end <= 1.0 + 1e-9, "{}", cues[0].end);
        // Without joins the first cue reads across the cut.
        assert_eq!(
            segment_words(&words, options, &mut ids())[0].text,
            "you look like"
        );
    }
    #[test]
    fn misheard_words_and_phrases_are_replaced_keeping_their_times() {
        let words = [
            w("I", 0., 0.1),
            w("used", 0.1, 0.3),
            w("power", 0.3, 0.6),
            w("move,", 0.6, 0.9),
            w("Chiki.", 1.0, 1.4),
        ];
        let fixed = replace_words(
            &words,
            &[
                ("power move".into(), "Powermove".into()),
                ("chiki".into(), "Chike".into()),
            ],
        );
        let texts: Vec<_> = fixed.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["I", "used", "Powermove,", "Chike."]);
        assert_eq!((fixed[2].start, fixed[2].end), (0.3, 0.9));
    }
    /// w230: a replacement of more words than it replaces still counts its
    /// words against maxWords (one 6-word cue came out of maxWords 3).
    #[test]
    fn a_longer_replacement_keeps_cue_lengths() {
        let words = [
            w("We", 0., 0.2),
            w("use", 0.25, 0.5),
            w("pm", 0.55, 0.9),
            w("daily.", 0.95, 1.4),
        ];
        let fixed = replace_words(&words, &[("pm".into(), "the Powermove app".into())]);
        let texts: Vec<_> = fixed.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, ["We", "use", "the", "Powermove", "app", "daily."]);
        assert!((fixed[2].start - 0.55).abs() < 1e-9 && (fixed[4].end - 0.9).abs() < 1e-9);
        assert!(fixed[2].end <= fixed[3].start + 1e-9 && fixed[3].end <= fixed[4].start + 1e-9);
        let options = SegmentOptions {
            max_words: 3,
            ..SegmentOptions::default()
        };
        let cues = segment_words(&fixed, options, &mut ids());
        assert!(
            cues.iter().all(|c| c.words.as_ref().unwrap().len() <= 3),
            "{cues:?}"
        );
    }
    #[test]
    fn pauses_and_sentences_start_cues_and_short_cues_linger() {
        let words = [
            w("Hello", 0., 0.4),
            w("there.", 0.45, 0.9),
            w("This", 1.0, 1.2),
            w("is", 1.25, 1.4),
            w("a", 1.45, 1.5),
            w("test", 1.55, 1.9),
            w("after", 3.0, 3.3),
        ];
        let cues = segment_words(&words, SegmentOptions::default(), &mut ids());
        let texts: Vec<_> = cues.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["Hello there.", "This is a test", "after"]);
        // Continuous speech never lingers; a cue before a pause does.
        assert_eq!(cues[0].end, 0.9);
        assert_eq!(cues[1].end, 2.3);
        assert_eq!(cues[2].end, 3.8);
        assert_eq!(cues[1].words.as_ref().unwrap().len(), 4);
        // A short sentence does not end a cue on its own.
        let short = segment_words(
            &[w("Hi.", 0., 0.3), w("You", 0.4, 0.6)],
            SegmentOptions::default(),
            &mut ids(),
        );
        assert_eq!(short[0].text, "Hi. You");
    }
    #[test]
    fn an_overfull_cue_breaks_at_its_last_clause_in_the_back_half() {
        let text = "one two three four five six, seven eight nine ten eleven twelve thirteen";
        let words: Vec<_> = text
            .split(' ')
            .enumerate()
            .map(|(i, t)| w(t, i as f64 * 0.3, i as f64 * 0.3 + 0.25))
            .collect();
        let options = SegmentOptions {
            max_chars_per_line: 20,
            ..Default::default()
        };
        let cues = segment_words(&words, options, &mut ids());
        assert_eq!(cues[0].text, "one two three four five six,");
        assert!(cues.iter().all(|c| display_length(&c.text) <= 40));
    }
    /// What w188's interview captions got wrong: a cue broke inside "the
    /// International Space Station.", and the orphaned "Station." opened the
    /// next sentence's cue. Cues now end where sentences do.
    #[test]
    fn a_sentence_tail_is_never_orphaned_into_the_next_sentence() {
        let text = "I have you loud and clear, and welcome aboard the International Space Station. \
            First, I just want to thank you for taking the time to chat with us today.";
        let words: Vec<_> = text
            .split_whitespace()
            .enumerate()
            .map(|(i, t)| w(t, 16. + i as f64 * 0.32, 16. + i as f64 * 0.32 + 0.28))
            .collect();
        let cues = segment_words(&words, SegmentOptions::default(), &mut ids());
        let texts: Vec<_> = cues.iter().map(|c| c.text.as_str()).collect();
        for cue in &texts {
            let first = cue.split_whitespace().next().unwrap();
            assert!(
                !sentence_end(first),
                "a cue opens with a sentence tail: {texts:?}"
            );
            assert!(display_length(cue) <= 84 + 84 / 8, "{texts:?}");
        }
        assert!(
            texts
                .iter()
                .any(|t| t.ends_with("International Space Station.")),
            "{texts:?}"
        );
        assert!(
            texts.last().unwrap().ends_with("chat with us today."),
            "{texts:?}"
        );
    }
}
