use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use rbook::Epub;
use regex::Regex;
use tauri::AppHandle;
use tokio_util::sync::CancellationToken;

use crate::library;
use crate::sasayaki::{self, SasayakiImage, SasayakiMatch, SasayakiMatchData};
use crate::transcriber::verdandi::{
    EnglishTranscribedSegment, FRAME_SHIFT_MS, SAMPLE_RATE, TIME_OFFSET_MS,
    VerdandiForceAlignResult, VerdandiModel,
};

const DUPLICATE_NGRAM: i32 = -1;
const MAX_GAP_WORDS: usize = 450;
const MAX_MYERS_EDIT_DISTANCE: usize = 260;
const EDGE_WINDOW_WORDS: usize = 96;
const EDGE_SLACK_WORDS: usize = 12;
const MAX_EDGE_ANCHOR_GAP: usize = 6;
const SKIP_ASYMMETRY_FLOOR: usize = 64;
const SKIP_ASYMMETRY_RATIO: usize = 4;
const MAX_SUBSTITUTION_WORDS: usize = 12;
const MIN_JOIN_SIMILARITY: f64 = 0.45;
const MIN_LONG_HUNK_SIMILARITY: f64 = 0.25;
const EDGE_SNAP_WORDS: usize = 2;
const MAX_INTERIOR_OMITTED_WORDS: usize = 3;
const MAX_UNIT_WORDS: usize = 24;
const MIN_SPLIT_WORDS: usize = 5;
const CUE_LEAD_IN_SEC: f64 = 0.08;
const CUE_TAIL_PAD_SEC: f64 = 0.12;
const MIN_CUE_DURATION_SEC: f64 = 0.28;
const MAX_OVERLAP_TRIM_SEC: f64 = 0.12;
const MAX_CHARS_PER_SECOND: f64 = 50.0;
const ENCODER_FRAME_MS: i64 = FRAME_SHIFT_MS;

static RE_HTML_COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").unwrap());
static RE_SKIPPED_BLOCKS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        "head", "rt", "rp", "script", "style", "iframe", "frame", "frameset", "object", "embed",
        "template", "noscript",
    ]
    .into_iter()
    .map(|tag| Regex::new(&format!(r"(?is)<{tag}\b[^>]*>.*?</{tag}\s*>")).unwrap())
    .collect()
});
static RE_SKIPPED_VOID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)<(?:base|meta|link|iframe|frame|object|embed)\b[^>]*/?>").unwrap()
});
static RE_BOUNDARY_TAGS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)</?(?:address|article|aside|blockquote|body|br|dd|div|dl|dt|fieldset|figcaption|figure|footer|form|h[1-6]|header|hr|img|image|li|main|nav|ol|p|picture|pre|section|svg|table|td|th|tr|ul|video|audio|canvas)\b[^>]*>",
    )
    .unwrap()
});
static RE_ANY_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());

static VARIANTS: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    let nums = [
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen",
        "nineteen", "twenty",
    ];
    for (n, word) in nums.iter().enumerate() {
        map.insert(n.to_string(), (*word).to_string());
    }
    for (uk, us) in [
        ("mister", "mr"),
        ("missus", "mrs"),
        ("jewellery", "jewelry"),
        ("marvellous", "marvelous"),
        ("pyjamas", "pajamas"),
        ("travelling", "traveling"),
        ("travelled", "traveled"),
    ] {
        map.insert(uk.to_string(), us.to_string());
    }
    let our_words = [
        "neighbour",
        "colour",
        "honour",
        "humour",
        "labour",
        "favour",
        "flavour",
        "rumour",
        "odour",
        "harbour",
        "armour",
        "parlour",
        "behaviour",
    ];
    for word in our_words {
        let us_base = word.replacen("our", "or", 1);
        for suffix in ["", "s", "ed", "ing"] {
            map.insert(format!("{word}{suffix}"), format!("{us_base}{suffix}"));
        }
    }
    for suffix in ["", "s", "ed", "ing"] {
        map.insert(format!("smoulder{suffix}"), format!("smolder{suffix}"));
    }
    for (uk, us) in [
        ("moustache", "mustache"),
        ("favourite", "favorite"),
        ("grey", "gray"),
        ("blonde", "blond"),
        ("defence", "defense"),
        ("offence", "offense"),
        ("licence", "license"),
        ("practise", "practice"),
        ("centre", "center"),
        ("theatre", "theater"),
        ("metre", "meter"),
        ("catalogue", "catalog"),
        ("dialogue", "dialog"),
    ] {
        map.insert(uk.to_string(), us.to_string());
        map.insert(format!("{uk}s"), format!("{us}s"));
    }
    for stem in ["reali", "recogni", "apologi", "organi"] {
        for suffix in ["e", "ed", "es", "ing"] {
            map.insert(format!("{stem}s{suffix}"), format!("{stem}z{suffix}"));
        }
    }
    map
});

static FUNCTION_WORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    [
        "the", "a", "an", "to", "of", "in", "and", "or", "it", "is", "was", "he", "she", "i",
        "at", "on", "as", "for", "by", "but", "with", "from", "that", "be", "are", "were", "had",
        "his", "her", "they", "we", "you", "its", "has", "have", "him", "their", "my", "me",
    ]
    .into_iter()
    .collect()
});

static DIALOGUE_TAG_WORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    [
        "said",
        "asked",
        "replied",
        "answered",
        "whispered",
        "snapped",
        "shouted",
        "muttered",
        "murmured",
        "yelled",
        "cried",
        "called",
        "added",
        "continued",
        "exclaimed",
        "groaned",
        "sighed",
        "grunted",
        "barked",
        "roared",
        "hissed",
        "laughed",
        "chuckled",
        "breathed",
        "gasped",
        "stammered",
        "interrupted",
        "finished",
        "saying",
    ]
    .into_iter()
    .collect()
});

static DOT_ABBREVIATIONS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    [
        "mr", "mrs", "ms", "dr", "prof", "sr", "jr", "st", "mt", "no", "vs", "etc", "rev", "gen",
        "col", "lt", "sgt", "capt", "maj", "hon", "esq", "inc", "ltd", "co", "corp", "dept",
        "vol", "ch", "fig",
    ]
    .into_iter()
    .collect()
});

fn is_function_word(w: &str) -> bool {
    FUNCTION_WORDS.contains(w)
}

fn is_dialogue_tag_word(w: &str) -> bool {
    DIALOGUE_TAG_WORDS.contains(w)
}

fn match_key(word: &str) -> String {
    VARIANTS
        .get(word)
        .cloned()
        .unwrap_or_else(|| word.to_string())
}

#[inline]
pub fn is_reader_matchable_char(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphanumeric()
    } else {
        let mut buf = [0u8; 4];
        sasayaki::RE_CHARACTER.is_match(c.encode_utf8(&mut buf))
    }
}

fn decode_html_entities(s: &str) -> String {
    let decoded_num = library::decode_numeric_entities(s);
    decoded_num
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&rsquo;", "\u{2019}")
        .replace("&lsquo;", "\u{2018}")
        .replace("&rdquo;", "\u{201D}")
        .replace("&ldquo;", "\u{201C}")
        .replace("&mdash;", "\u{2014}")
        .replace("&ndash;", "\u{2013}")
        .replace("&hellip;", "\u{2026}")
        .replace("&laquo;", "\u{00AB}")
        .replace("&raquo;", "\u{00BB}")
        .replace("&bull;", "\u{2022}")
        .replace("&middot;", "\u{00B7}")
        .replace("&copy;", "\u{00A9}")
        .replace("&reg;", "\u{00AE}")
        .replace("&trade;", "\u{2122}")
        .replace("&times;", "\u{00D7}")
        .replace("&divide;", "\u{00F7}")
        .replace("&deg;", "\u{00B0}")
        .replace("&sect;", "\u{00A7}")
        .replace("&para;", "\u{00B6}")
        .replace("&eacute;", "\u{00E9}")
        .replace("&egrave;", "\u{00E8}")
        .replace("&ecirc;", "\u{00EA}")
        .replace("&aacute;", "\u{00E1}")
        .replace("&agrave;", "\u{00E0}")
        .replace("&oacute;", "\u{00F3}")
        .replace("&uacute;", "\u{00FA}")
        .replace("&iuml;", "\u{00EF}")
        .replace("&ccedil;", "\u{00E7}")
        .replace("&ntilde;", "\u{00F1}")
}

fn count_visible_matchable_chars(html_fragment: &str) -> usize {
    extract_visible_chapter_text(html_fragment)
        .chars()
        .filter(|&c| is_reader_matchable_char(c))
        .count()
}

/// Extracts visible text from chapter HTML preserving block breaks (`\n`) while collapsing raw
/// inline line breaks into spaces, mirroring both `SasayakiEnglishProjection` and WebView DOM.
pub fn extract_visible_chapter_text(html: &str) -> String {
    let body = library::body(html);
    let mut cleaned = RE_HTML_COMMENT.replace_all(body, "").into_owned();
    for re in RE_SKIPPED_BLOCKS.iter() {
        cleaned = re.replace_all(&cleaned, "").into_owned();
    }
    let no_void = RE_SKIPPED_VOID.replace_all(&cleaned, "");
    let with_blocks = RE_BOUNDARY_TAGS.replace_all(&no_void, "\u{1}");
    let stripped = RE_ANY_TAG.replace_all(&with_blocks, "");
    let decoded = decode_html_entities(&stripped);

    let mut out = String::with_capacity(decoded.len());
    for c in decoded.chars() {
        match c {
            '\u{1}' => {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
            }
            '\n' | '\r' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

#[derive(Clone, Debug)]
struct BookWord {
    norm: String,
    chapter_index: usize,
    match_start: usize,
    match_end: usize,
    vis_start: usize,
    vis_end: usize,
    starts_block: bool,
    ends_sentence: bool,
    ends_clause: bool,
}

#[derive(Clone, Debug)]
struct BookUnit {
    chapter_index: usize,
    chapter_visible_idx: usize,
    chapter_match_count: usize,
    word_start: usize,
    word_end: usize,
}

#[derive(Clone, Debug)]
struct SpeechWord {
    norm: String,
    start_sec: f64,
    end_sec: f64,
    seg_raw_start_sec: f64,
    seg_raw_end_sec: f64,
    seg_index: i32,
}

#[derive(Clone, Copy, Debug)]
struct WordTiming {
    first_speech_idx: Option<usize>,
    last_speech_idx: Option<usize>,
    seg_raw_start_sec: f64,
    seg_raw_end_sec: f64,
    first_seg_index: i32,
    last_seg_index: i32,
    exact: bool,
    start_sec: f64,
    end_sec: f64,
}

impl WordTiming {
    fn from_speech(idx: usize, sw: &SpeechWord, exact: bool) -> Self {
        Self {
            first_speech_idx: Some(idx),
            last_speech_idx: Some(idx),
            seg_raw_start_sec: sw.seg_raw_start_sec,
            seg_raw_end_sec: sw.seg_raw_end_sec,
            first_seg_index: sw.seg_index,
            last_seg_index: sw.seg_index,
            exact,
            start_sec: sw.start_sec,
            end_sec: sw.end_sec,
        }
    }

    fn from_span(
        first_idx: usize,
        first: &SpeechWord,
        last_idx: usize,
        last: &SpeechWord,
        exact: bool,
        start_sec: f64,
        end_sec: f64,
    ) -> Self {
        Self {
            first_speech_idx: Some(first_idx),
            last_speech_idx: Some(last_idx),
            seg_raw_start_sec: first.seg_raw_start_sec,
            seg_raw_end_sec: last.seg_raw_end_sec,
            first_seg_index: first.seg_index,
            last_seg_index: last.seg_index,
            exact,
            start_sec,
            end_sec,
        }
    }

    fn from_acoustic(start_sec: f64, end_sec: f64) -> Self {
        Self {
            first_speech_idx: None,
            last_speech_idx: None,
            seg_raw_start_sec: start_sec,
            seg_raw_end_sec: end_sec,
            first_seg_index: -1,
            last_seg_index: -1,
            exact: true,
            start_sec,
            end_sec,
        }
    }
}

#[derive(Clone)]
struct Cue {
    item: SasayakiMatch,
    from: usize,
    to: usize,
    exact: usize,
    timed: usize,
}

#[derive(Clone, Copy, Debug)]
struct Anchor {
    speech: usize,
    book: usize,
}

// ---------------------------------------------------------------------------
// Acoustic gap refiner types and helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct AcousticGapCandidate {
    pub first_book_index: usize,
    pub words: Vec<String>,
    pub start_sec: f64,
    pub end_sec: f64,
    pub untimed_count: usize,
}

impl AcousticGapCandidate {
    fn duration(&self) -> f64 {
        self.end_sec - self.start_sec
    }

    fn target(&self) -> Option<AcousticTarget> {
        let mut text = String::new();
        let mut ranges = Vec::with_capacity(self.words.len());
        for (i, raw) in self.words.iter().enumerate() {
            let key: String = raw
                .to_lowercase()
                .trim_end_matches('.')
                .replace(['\u{2019}', '\u{02BC}'], "'");
            let spoken = match key.as_str() {
                "mr" => "mister".to_string(),
                "mrs" => "missus".to_string(),
                "dr" => "doctor".to_string(),
                "st" => "saint".to_string(),
                _ => {
                    if key.is_empty() {
                        return None;
                    }
                    if key.len() <= 4 && key.bytes().all(|b| b.is_ascii_digit()) {
                        let n: u32 = key.parse().ok()?;
                        pronounce_number(n)?
                    } else if key
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b == b'\'')
                    {
                        key.clone()
                    } else {
                        return None;
                    }
                }
            };
            if i > 0 {
                text.push(' ');
            }
            let start = text.len();
            text.push_str(&spoken);
            let end = text.len();
            ranges.push(AcousticWordRange {
                book_index: self.first_book_index + i,
                key: key.replace('\'', ""),
                tok_start: start,
                tok_end: end,
            });
        }
        Some(AcousticTarget { text, ranges })
    }

    fn confirmed(
        &self,
        target: &AcousticTarget,
        hits: &[AcousticWordHit],
    ) -> Vec<AcousticWordHit> {
        let ranges = &target.ranges;
        if hits.len() != ranges.len() {
            return Vec::new();
        }
        let valid: Vec<bool> = hits
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let len = ranges[i].key.len();
                let dur = h.end_sec - h.start_sec;
                let min_dur = 0.02 * (len.min(6) as f64) - 1e-9;
                h.book_index == ranges[i].book_index
                    && h.llr.is_finite()
                    && h.start_sec >= self.start_sec - 0.15
                    && h.end_sec <= self.end_sec + 0.15
                    && dur >= min_dur
                    && dur <= 2.5
            })
            .collect();

        let accepted = |i: usize| -> bool {
            if !valid[i] {
                return false;
            }
            if hits[i].llr >= -1.85 {
                return true;
            }
            if hits[i].llr < -2.60 || i == 0 || i + 1 == hits.len() {
                return false;
            }
            let left = &hits[i - 1];
            let right = &hits[i + 1];
            valid[i - 1]
                && valid[i + 1]
                && left.llr >= -1.30
                && right.llr >= -1.30
                && (right.start_sec - left.end_sec) <= 0.5
        };

        let mut result = Vec::new();
        let add_run = |from: usize, to: usize, result: &mut Vec<AcousticWordHit>| {
            let mut lo = from;
            let mut hi = to;
            let weak_edge = |idx: usize| !ranges[idx].is_content() && hits[idx].llr < -1.30;
            while lo < hi && weak_edge(lo) {
                lo += 1;
            }
            while lo < hi && weak_edge(hi - 1) {
                hi -= 1;
            }
            if lo == hi {
                return;
            }
            let duration = hits[hi - 1].end_sec - hits[lo].start_sec;
            if duration <= 0.0 {
                return;
            }
            let content_indices: Vec<usize> = (lo..hi).filter(|&i| ranges[i].is_content()).collect();
            if content_indices.is_empty() {
                return;
            }
            if hi - lo == 1
                && (ranges[lo].key.len() < 6 || hits[lo].llr < -0.75 || duration < 0.25)
            {
                return;
            }
            let mean: f64 = (lo..hi).map(|i| hits[i].llr).sum::<f64>() / (hi - lo) as f64;
            let content_mean: f64 = content_indices.iter().map(|&i| hits[i].llr).sum::<f64>()
                / content_indices.len() as f64;
            if mean < -1.45 || content_mean < -1.45 {
                return;
            }
            let total_chars: usize = (lo..hi).map(|i| ranges[i].key.len()).sum();
            let char_rate = total_chars as f64 / duration;
            if !(2.5..=45.0).contains(&char_rate) {
                return;
            }
            if hi - lo <= 4
                && (from..to).any(|i| is_dialogue_tag_word(&ranges[i].key))
                && (mean < -0.85 || (from..to).any(|i| hits[i].llr < -1.0))
            {
                return;
            }
            result.extend_from_slice(&hits[lo..hi]);
        };

        let mut from = 0usize;
        for i in 0..hits.len() {
            if !accepted(i) {
                add_run(from, i, &mut result);
                from = i + 1;
            } else if i > from && hits[i].start_sec < hits[i - 1].end_sec {
                return Vec::new();
            }
        }
        add_run(from, hits.len(), &mut result);
        result
    }
}

fn pronounce_number(n: u32) -> Option<String> {
    const SMALL: &[&str] = &[
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen",
        "nineteen",
    ];
    const TENS: &[&str] = &[
        "zero", "ten", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty",
        "ninety",
    ];
    if n >= 10_000 {
        return None;
    }
    let rem = |base: u32| -> Option<String> {
        if n % base == 0 {
            Some(String::new())
        } else {
            Some(format!(" {}", pronounce_number(n % base)?))
        }
    };
    if n < 20 {
        Some(SMALL[n as usize].to_string())
    } else if n < 100 {
        Some(format!("{}{}", TENS[(n / 10) as usize], rem(10)?))
    } else if n < 1000 {
        Some(format!("{} hundred{}", SMALL[(n / 100) as usize], rem(100)?))
    } else if (1100..=1999).contains(&n) {
        let prefix = pronounce_number(n / 100)?;
        let tail = match n % 100 {
            0 => " hundred".to_string(),
            1..=9 => format!(" oh{}", rem(100)?),
            _ => rem(100)?,
        };
        Some(format!("{prefix}{tail}"))
    } else {
        Some(format!(
            "{} thousand{}",
            SMALL[(n / 1000) as usize],
            rem(1000)?
        ))
    }
}

#[derive(Clone, Debug)]
struct AcousticWordRange {
    book_index: usize,
    key: String,
    tok_start: usize,
    tok_end: usize,
}

impl AcousticWordRange {
    fn is_content(&self) -> bool {
        !is_function_word(&self.key) && !is_dialogue_tag_word(&self.key)
    }
}

#[derive(Clone, Debug)]
struct AcousticTarget {
    text: String,
    ranges: Vec<AcousticWordRange>,
}

impl AcousticTarget {
    fn aggregate(
        &self,
        alignment: &VerdandiForceAlignResult,
        origin_sec: f64,
        frame_shift_ms: i64,
        time_offset_ms: i64,
    ) -> Vec<AcousticWordHit> {
        let time = |frame: i32| origin_sec + (time_offset_ms + i64::from(frame) * frame_shift_ms) as f64 / 1000.0;
        let bytes = self.text.as_bytes();
        self.ranges
            .iter()
            .map(|word| {
                let mut sum = 0.0f64;
                let mut count = 0usize;
                for i in word.tok_start..word.tok_end {
                    if bytes[i] == b' ' {
                        continue;
                    }
                    sum += f64::from(alignment.llr[i]);
                    count += 1;
                }
                let mean_llr = if count > 0 { sum / count as f64 } else { f64::NEG_INFINITY };
                AcousticWordHit {
                    book_index: word.book_index,
                    start_sec: time(alignment.start_frames[word.tok_start]),
                    end_sec: time(alignment.end_frames[word.tok_end - 1]),
                    llr: mean_llr,
                }
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AcousticWordHit {
    pub book_index: usize,
    pub start_sec: f64,
    pub end_sec: f64,
    pub llr: f64,
}

#[derive(Clone, Copy, Debug)]
struct AcousticWindow {
    start_sample: u64,
    sample_count: usize,
}

impl AcousticWindow {
    fn origin_sec(&self) -> f64 {
        self.start_sample as f64 / SAMPLE_RATE as f64
    }
}

#[derive(Clone, Debug)]
struct AcousticPlan {
    gap: AcousticGapCandidate,
    target: AcousticTarget,
    windows: Vec<AcousticWindow>,
}

fn plan_acoustic_gaps(
    gaps: Vec<AcousticGapCandidate>,
    cancel: &CancellationToken,
) -> Vec<AcousticPlan> {
    let mut plans = Vec::new();
    let mut budget = 420 * SAMPLE_RATE;
    let pad = 3 * SAMPLE_RATE / 10;
    let frame = (ENCODER_FRAME_MS as usize) * SAMPLE_RATE / 1000;

    let mut candidates: Vec<AcousticGapCandidate> = gaps
        .into_iter()
        .filter(|g| {
            let d = g.duration();
            (0.45..=24.0).contains(&d)
                && g.untimed_count > 0
                && !(d < 1.2 && g.untimed_count as f64 > d * 7.5)
        })
        .collect();
    candidates.sort_by(|a, b| {
        let sa = (a.untimed_count as f64).min(a.duration() * 4.5);
        let sb = (b.untimed_count as f64).min(b.duration() * 4.5);
        sb.total_cmp(&sa)
    });

    for gap in candidates {
        if cancel.is_cancelled() || plans.len() == 150 {
            break;
        }
        let raw_start = (gap.start_sec * SAMPLE_RATE as f64).round() as i64 - pad as i64;
        let start = raw_start.max(0) as u64;
        let raw_end = (gap.end_sec * SAMPLE_RATE as f64).round() as i64 + pad as i64;
        if raw_end <= start as i64 {
            continue;
        }
        let length = (raw_end as u64 - start) as usize;
        let windows = if length <= 155 * SAMPLE_RATE / 10 {
            vec![AcousticWindow {
                start_sample: start,
                sample_count: length,
            }]
        } else {
            let middle = (length / (2 * frame)) * frame;
            if middle < pad || length < middle {
                continue;
            }
            vec![
                AcousticWindow {
                    start_sample: start,
                    sample_count: middle + pad,
                },
                AcousticWindow {
                    start_sample: start + (middle - pad) as u64,
                    sample_count: length - middle + pad,
                },
            ]
        };
        let cost: usize = windows.iter().map(|w| w.sample_count).sum();
        if cost > budget {
            continue;
        }
        let Some(target) = gap.target() else {
            continue;
        };
        if !target.ranges.iter().any(AcousticWordRange::is_content)
            || (target.ranges.len() == 1 && target.ranges[0].key.len() < 6)
        {
            continue;
        }
        let bytes = target.text.as_bytes();
        let repeats = (1..bytes.len()).filter(|&i| bytes[i] == bytes[i - 1]).count();
        if bytes.len() + repeats > length / frame {
            continue;
        }
        budget -= cost;
        plans.push(AcousticPlan {
            gap,
            target,
            windows,
        });
    }
    plans
}

fn encode_windows(
    windows: &[AcousticWindow],
    vocab_size: usize,
    frame_shift_ms: i64,
    mut encode: impl FnMut(AcousticWindow) -> Option<(Vec<f32>, usize)>,
) -> Option<(Vec<f32>, usize)> {
    let first = encode(*windows.first()?)?;
    if windows.len() == 1 {
        return Some(first);
    }
    let (second, second_frames) = encode(*windows.last()?)?;
    let delta = windows.last()?.start_sample.checked_sub(windows.first()?.start_sample)?;
    let shift = (SAMPLE_RATE as u64) * (frame_shift_ms as u64) / 1000;
    if shift == 0 || delta % shift != 0 {
        return None;
    }
    let offset = (delta / shift) as usize;
    if first.1 < offset {
        return None;
    }
    let skip = (first.1 - offset) / 2;
    if skip >= second_frames {
        return None;
    }
    let frames = offset + second_frames;
    let mut joined = vec![0.0f32; frames * vocab_size];
    let cut = (offset + skip) * vocab_size;
    joined[..cut].copy_from_slice(&first.0[..cut]);
    joined[cut..].copy_from_slice(&second[skip * vocab_size..second_frames * vocab_size]);
    Some((joined, frames))
}

#[cfg(windows)]
pub struct LocalAcousticRefiner<'a> {
    pub model: Arc<VerdandiModel>,
    pub audio_path: &'a Path,
    pub on_progress: Option<Box<dyn Fn(usize, usize, Option<f64>) + Send + Sync + 'a>>,
}

// ---------------------------------------------------------------------------
// Main English word-stream EPUB aligner
// ---------------------------------------------------------------------------

pub struct EnglishAligner {
    chapter_visibles: Vec<String>,
    chapter_to_visible: HashMap<usize, usize>,
    book_words: Vec<BookWord>,
    book_units: Vec<BookUnit>,
    unique_3grams: HashMap<u64, i32>,
    unique_4grams: HashMap<u64, i32>,
    images: Vec<SasayakiImage>,
}

impl EnglishAligner {
    pub fn from_app(
        app: &AppHandle,
        id: &str,
        cancel: &CancellationToken,
    ) -> Result<Self, String> {
        let path =
            library::book_epub_path(app, id).ok_or_else(|| format!("Book {id} was not found"))?;
        Self::from_epub_path(&path, cancel)
    }

    pub fn from_epub_path(path: &Path, cancel: &CancellationToken) -> Result<Self, String> {
        let epub = Epub::open(path).map_err(|e| e.to_string())?;
        let guide_toc: HashSet<String> = epub
            .toc()
            .landmarks()
            .iter()
            .flat_map(|landmarks| landmarks.flatten())
            .filter(|entry| {
                entry
                    .kind_raw()
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("toc"))
            })
            .filter_map(|entry| {
                entry.manifest_entry().and_then(|item| {
                    item.resource()
                        .key()
                        .value()
                        .map(library::normalize_resource_key)
                })
            })
            .collect();

        let mut chapters = Vec::new();
        let mut images = Vec::new();
        for (spine_index, entry) in epub.spine().iter().enumerate() {
            if cancel.is_cancelled() {
                break;
            }
            if !entry.is_linear() {
                continue;
            }
            let Some(item) = library::spine_item(&entry) else {
                continue;
            };
            if item.properties().as_str().contains("nav") {
                continue;
            }
            let key = item
                .resource()
                .key()
                .value()
                .map(library::normalize_resource_key);
            if key.is_some_and(|k| {
                let path = k.to_lowercase();
                guide_toc.contains(&k)
                    || path.contains("toc")
                    || path.contains("caution")
                    || path.contains("colophon")
            }) {
                continue;
            }
            let Ok(content) = item.read_str() else {
                continue;
            };
            let body = library::body(&content);
            for (image_index, offset) in library::image_starts(body).enumerate() {
                images.push(SasayakiImage {
                    chapter_index: spine_index,
                    image_index,
                    offset: count_visible_matchable_chars(&body[..offset]),
                });
            }
            chapters.push((spine_index, content));
        }

        Ok(Self::from_html_chapters(chapters, images, cancel))
    }

    pub fn from_html_chapters(
        chapters: Vec<(usize, String)>,
        images: Vec<SasayakiImage>,
        cancel: &CancellationToken,
    ) -> Self {
        let mut chapter_visibles = Vec::with_capacity(chapters.len());
        let mut chapter_to_visible = HashMap::with_capacity(chapters.len());
        let mut words = Vec::with_capacity(16_384);
        let mut units = Vec::with_capacity(4_096);

        for (chapter_index, html) in chapters {
            if cancel.is_cancelled() {
                break;
            }
            let visible = extract_visible_chapter_text(&html);
            let visible_idx = chapter_visibles.len();
            let chapter_start_word = words.len();
            let chapter_match_count = extract_book_words(chapter_index, &visible, &mut words);
            let chapter_end_word = words.len();
            chapter_visibles.push(visible);
            chapter_to_visible.insert(chapter_index, visible_idx);
            if chapter_end_word > chapter_start_word && chapter_match_count > 0 {
                build_chapter_units(
                    chapter_index,
                    visible_idx,
                    chapter_match_count,
                    &words,
                    chapter_start_word,
                    chapter_end_word,
                    &mut units,
                );
            }
        }

        let unique_3grams = build_unique_ngram_index(&words, 3, cancel);
        let unique_4grams = build_unique_ngram_index(&words, 4, cancel);
        Self {
            chapter_visibles,
            chapter_to_visible,
            book_words: words,
            book_units: units,
            unique_3grams,
            unique_4grams,
            images,
        }
    }

    #[cfg(test)]
    pub fn total_matchable_chars(&self) -> usize {
        let mut by_ch: HashMap<usize, usize> = HashMap::new();
        for u in &self.book_units {
            by_ch.entry(u.chapter_index).or_insert(u.chapter_match_count);
        }
        by_ch.values().sum()
    }

    pub fn align(
        &self,
        segments: &[EnglishTranscribedSegment],
        final_pass: bool,
        #[cfg(windows)] refiner: Option<&LocalAcousticRefiner<'_>>,
        cancel: &CancellationToken,
    ) -> SasayakiMatchData {
        if cancel.is_cancelled() || segments.is_empty() || self.book_words.is_empty() {
            return SasayakiMatchData {
                matches: Vec::new(),
                unmatched: 0,
                partial: !final_pass,
                images: self.images.clone(),
            };
        }

        let speech_words = extract_speech_words(segments, cancel);
        if speech_words.is_empty() || cancel.is_cancelled() {
            return SasayakiMatchData {
                matches: Vec::new(),
                unmatched: 0,
                partial: !final_pass,
                images: self.images.clone(),
            };
        }

        let anchors = self.find_global_anchors(&speech_words, cancel);
        if cancel.is_cancelled() {
            return SasayakiMatchData {
                matches: Vec::new(),
                unmatched: 0,
                partial: true,
                images: self.images.clone(),
            };
        }

        if anchors.is_empty() {
            #[cfg(windows)]
            let opt_refiner = refiner.filter(|_| final_pass);
            if let Some(fallback) = self.try_short_book_alignment(
                segments.len(),
                &speech_words,
                final_pass,
                #[cfg(windows)]
                opt_refiner,
                cancel,
            ) {
                return fallback;
            }
            return SasayakiMatchData {
                matches: Vec::new(),
                unmatched: 0,
                partial: !final_pass,
                images: self.images.clone(),
            };
        }

        let mut timings: Vec<Option<WordTiming>> = vec![None; self.book_words.len()];
        for anchor in &anchors {
            timings[anchor.book] = Some(WordTiming::from_speech(
                anchor.speech,
                &speech_words[anchor.speech],
                true,
            ));
        }

        // Align head before first anchor
        let first_anchor = anchors[0];
        if first_anchor.speech > 0 && first_anchor.book > 0 {
            let head_book_start = first_anchor
                .book
                .saturating_sub(EDGE_WINDOW_WORDS.min(first_anchor.speech + 24));
            let head_speech_start = first_anchor.speech.saturating_sub(
                EDGE_WINDOW_WORDS.min((first_anchor.book - head_book_start) + 24),
            );
            self.align_span(
                &speech_words,
                head_speech_start,
                first_anchor.speech,
                head_book_start,
                first_anchor.book,
                &mut timings,
                0,
                false,
                cancel,
            );
        }

        // Align between consecutive anchors
        let mut large_skip_indices = Vec::new();
        for i in 0..anchors.len().saturating_sub(1) {
            if (i & 63) == 0 && cancel.is_cancelled() {
                break;
            }
            let cur = anchors[i];
            let next = anchors[i + 1];
            let s_start = cur.speech + 1;
            let s_end = next.speech;
            let b_start = cur.book + 1;
            let b_end = next.book;
            if s_start >= s_end || b_start >= b_end {
                continue;
            }
            let ds = s_end - s_start;
            let db = b_end - b_start;
            if ds <= MAX_GAP_WORDS
                && db <= MAX_GAP_WORDS
                && db <= SKIP_ASYMMETRY_FLOOR.max(ds * SKIP_ASYMMETRY_RATIO)
                && ds <= SKIP_ASYMMETRY_FLOOR.max(db * SKIP_ASYMMETRY_RATIO)
            {
                self.align_span(
                    &speech_words,
                    s_start,
                    s_end,
                    b_start,
                    b_end,
                    &mut timings,
                    0,
                    false,
                    cancel,
                );
            } else {
                large_skip_indices.push(i);
            }
        }

        // Align tail after last anchor
        let last_anchor = *anchors.last().unwrap();
        let tail_s_start = last_anchor.speech + 1;
        let tail_b_start = last_anchor.book + 1;
        if tail_s_start < speech_words.len() && tail_b_start < self.book_words.len() {
            let rem_s = speech_words.len() - tail_s_start;
            let rem_b = self.book_words.len() - tail_b_start;
            let tail_s_end = tail_s_start + rem_s.min(EDGE_WINDOW_WORDS.min(rem_b + 24));
            let tail_b_end = tail_b_start + rem_b.min(EDGE_WINDOW_WORDS.min(rem_s + 24));
            self.align_span(
                &speech_words,
                tail_s_start,
                tail_s_end,
                tail_b_start,
                tail_b_end,
                &mut timings,
                0,
                false,
                cancel,
            );
        }

        // Global book-match coherence gate (wrong-book rejection)
        let exact_book_words = timings
            .iter()
            .filter(|t| t.is_some_and(|w| w.exact))
            .count();
        if !passes_coherence_gate(
            exact_book_words,
            speech_words.len(),
            self.book_words.len(),
            final_pass,
        ) {
            return SasayakiMatchData {
                matches: Vec::new(),
                unmatched: 0,
                partial: !final_pass,
                images: self.images.clone(),
            };
        }

        for i in large_skip_indices {
            if cancel.is_cancelled() {
                break;
            }
            let cur = anchors[i];
            let next = anchors[i + 1];
            self.align_large_skip_gap(
                &speech_words,
                cur.speech + 1,
                next.speech,
                cur.book + 1,
                next.book,
                &mut timings,
                cancel,
            );
        }

        #[cfg(windows)]
        let opt_refiner = refiner.filter(|_| final_pass);
        self.finish_alignment(
            &timings,
            segments.len(),
            &speech_words,
            final_pass,
            #[cfg(windows)]
            opt_refiner,
            cancel,
        )
    }

    fn try_short_book_alignment(
        &self,
        segment_count: usize,
        speech_words: &[SpeechWord],
        final_pass: bool,
        #[cfg(windows)] refiner: Option<&LocalAcousticRefiner<'_>>,
        cancel: &CancellationToken,
    ) -> Option<SasayakiMatchData> {
        if self.book_words.len() > 250 || speech_words.len() > 300 {
            return None;
        }
        let mut timings: Vec<Option<WordTiming>> = vec![None; self.book_words.len()];
        self.align_span(
            speech_words,
            0,
            speech_words.len(),
            0,
            self.book_words.len(),
            &mut timings,
            0,
            false,
            cancel,
        );
        let exact_count = timings
            .iter()
            .filter(|t| t.is_some_and(|w| w.exact))
            .count();
        let ref_min = speech_words.len().min(self.book_words.len());
        let min_required = 4usize.min(ref_min).max(1);
        if exact_count < min_required || exact_count * 3 < ref_min {
            return None;
        }
        Some(self.finish_alignment(
            &timings,
            segment_count,
            speech_words,
            final_pass,
            #[cfg(windows)]
            refiner,
            cancel,
        ))
    }

    fn finish_alignment(
        &self,
        timings: &[Option<WordTiming>],
        segment_count: usize,
        speech: &[SpeechWord],
        final_pass: bool,
        #[cfg(windows)] refiner: Option<&LocalAcousticRefiner<'_>>,
        cancel: &CancellationToken,
    ) -> SasayakiMatchData {
        #[cfg(windows)]
        if let Some(refiner) = refiner {
            let plans = plan_acoustic_gaps(self.acoustic_gaps(timings, cancel), cancel);
            if !plans.is_empty() && !cancel.is_cancelled() {
                let hits_vec = run_local_acoustic_refiner(refiner, &plans, cancel);
                if !hits_vec.is_empty() && !cancel.is_cancelled() {
                    let hits: HashMap<usize, AcousticWordHit> =
                        hits_vec.into_iter().map(|h| (h.book_index, h)).collect();
                    let mut updated = timings.to_vec();
                    let mut rejected = vec![false; timings.len()];
                    for plan in &plans {
                        let ranges: Vec<&AcousticWordRange> = plan
                            .target
                            .ranges
                            .iter()
                            .filter(|r| {
                                timings[r.book_index].is_none()
                                    || self.isolated_function_anchor(timings, r.book_index)
                            })
                            .collect();
                        if !ranges.iter().any(|r| hits.contains_key(&r.book_index)) {
                            continue;
                        }
                        for range in ranges {
                            let idx = range.book_index;
                            if let Some(hit) = hits.get(&idx) {
                                updated[idx] =
                                    Some(WordTiming::from_acoustic(hit.start_sec, hit.end_sec));
                            } else if timings[idx].is_none() {
                                rejected[idx] = true;
                            } else {
                                updated[idx] = None;
                            }
                        }
                    }
                    let refined = self.emit_matches(
                        &updated,
                        segment_count,
                        speech,
                        final_pass,
                        Some(&rejected),
                        cancel,
                    );
                    if !refined.matches.is_empty() {
                        return refined;
                    }
                }
            }
        }
        self.emit_matches(timings, segment_count, speech, final_pass, None, cancel)
    }

    fn isolated_function_anchor(&self, timings: &[Option<WordTiming>], index: usize) -> bool {
        let cur_exact = timings[index].is_some_and(|t| t.exact);
        if !cur_exact || !is_function_word(&self.book_words[index].norm) {
            return false;
        }
        let prev_exact = index > 0 && timings[index - 1].is_some_and(|t| t.exact);
        let next_exact = index + 1 < timings.len() && timings[index + 1].is_some_and(|t| t.exact);
        !prev_exact && !next_exact
    }

    fn acoustic_gaps(
        &self,
        timings: &[Option<WordTiming>],
        cancel: &CancellationToken,
    ) -> Vec<AcousticGapCandidate> {
        let mut gaps = Vec::new();
        let mut left: Option<usize> = None;
        for right in 0..timings.len() {
            if (right & 255) == 0 && cancel.is_cancelled() {
                break;
            }
            let Some(anchor) = timings[right] else {
                continue;
            };
            if !anchor.exact || self.isolated_function_anchor(timings, right) {
                continue;
            }
            let prev = left;
            left = Some(right);
            let Some(prev) = prev else {
                continue;
            };
            let span = right - prev;
            if !(2..=MAX_GAP_WORDS).contains(&span) {
                continue;
            }
            let start = timings[prev].unwrap().end_sec;
            let dur = anchor.start_sec - start;
            if !(0.45..=24.0).contains(&dur) {
                continue;
            }
            let chapter = self.book_words[prev].chapter_index;
            if chapter != self.book_words[right].chapter_index {
                continue;
            }
            let mut untimed_count = 0usize;
            let mut missing_content = false;
            for idx in (prev + 1)..right {
                if timings[idx].is_some() {
                    continue;
                }
                untimed_count += 1;
                let key = &self.book_words[idx].norm;
                if !is_function_word(key) && !is_dialogue_tag_word(key) {
                    missing_content = true;
                }
            }
            if !missing_content {
                continue;
            }
            let Some(&vis_idx) = self.chapter_to_visible.get(&chapter) else {
                continue;
            };
            let visible = &self.chapter_visibles[vis_idx];
            let words: Vec<String> = ((prev + 1)..right)
                .map(|i| {
                    let w = &self.book_words[i];
                    visible[w.vis_start..w.vis_end].to_string()
                })
                .collect();
            gaps.push(AcousticGapCandidate {
                first_book_index: prev + 1,
                words,
                start_sec: start,
                end_sec: anchor.start_sec,
                untimed_count,
            });
        }
        gaps
    }

    fn find_global_anchors(
        &self,
        speech_words: &[SpeechWord],
        cancel: &CancellationToken,
    ) -> Vec<Anchor> {
        let n = speech_words.len();
        if n < 3 || self.book_words.len() < 3 {
            return Vec::new();
        }
        let mut raw_hits = Vec::with_capacity(n / 2 + 16);
        let mut i = 0usize;
        while i + 3 <= n {
            if (i & 255) == 0 && cancel.is_cancelled() {
                break;
            }
            let h3 = ngram_hash3(
                &speech_words[i].norm,
                &speech_words[i + 1].norm,
                &speech_words[i + 2].norm,
            );
            if let Some(&b3) = self.unique_3grams.get(&h3)
                && b3 >= 0
                && self.matches_ngram(speech_words, i, b3 as usize, 3)
            {
                raw_hits.push(Anchor {
                    speech: i,
                    book: b3 as usize,
                });
                i += 1;
                continue;
            }
            if i + 4 <= n {
                let h4 = ngram_hash4(
                    &speech_words[i].norm,
                    &speech_words[i + 1].norm,
                    &speech_words[i + 2].norm,
                    &speech_words[i + 3].norm,
                );
                if let Some(&b4) = self.unique_4grams.get(&h4)
                    && b4 >= 0
                    && self.matches_ngram(speech_words, i, b4 as usize, 4)
                {
                    raw_hits.push(Anchor {
                        speech: i,
                        book: b4 as usize,
                    });
                }
            }
            i += 1;
        }
        if raw_hits.is_empty() {
            return Vec::new();
        }
        let lis = longest_increasing_subsequence(&raw_hits, cancel);
        if lis.is_empty() {
            return Vec::new();
        }
        if lis.len() <= 2 {
            return if lis.len() == 2 && is_consistent_pair(lis[0], lis[1]) {
                lis
            } else {
                Vec::new()
            };
        }
        let mut filtered = Vec::with_capacity(lis.len());
        for idx in 0..lis.len() {
            let cur = lis[idx];
            let lo = idx.saturating_sub(6);
            let hi = (idx + 6).min(lis.len() - 1);
            let mut supported = false;
            for j in lo..=hi {
                if j == idx {
                    continue;
                }
                let other = lis[j];
                let ok = if j < idx {
                    is_consistent_pair(other, cur)
                } else {
                    is_consistent_pair(cur, other)
                };
                if ok {
                    supported = true;
                    break;
                }
            }
            if supported {
                filtered.push(cur);
            }
        }
        filtered
    }

    fn matches_ngram(&self, speech: &[SpeechWord], s_idx: usize, b_idx: usize, n: usize) -> bool {
        if b_idx + n > self.book_words.len() || s_idx + n > speech.len() {
            return false;
        }
        for k in 0..n {
            if speech[s_idx + k].norm != self.book_words[b_idx + k].norm {
                return false;
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn align_large_skip_gap(
        &self,
        speech_words: &[SpeechWord],
        s_start: usize,
        s_end: usize,
        b_start: usize,
        b_end: usize,
        timings: &mut [Option<WordTiming>],
        cancel: &CancellationToken,
    ) {
        let left = self.evaluate_edge_candidate(
            speech_words,
            s_start,
            s_end,
            b_start,
            b_end,
            false,
            cancel,
        );
        let right = self.evaluate_edge_candidate(
            speech_words,
            s_start,
            s_end,
            b_start,
            b_end,
            true,
            cancel,
        );
        match (left, right) {
            (None, None) => {}
            (Some(l), Some(r))
                if l.speech_end <= r.speech_start && l.book_end <= r.book_start =>
            {
                commit_edge_candidate(&l, timings);
                commit_edge_candidate(&r, timings);
            }
            (left, right) => {
                let pick_right = match (&left, &right) {
                    (_, None) => false,
                    (None, Some(_)) => true,
                    (Some(l), Some(r)) => r.score >= l.score,
                };
                if pick_right {
                    let winner = right.unwrap();
                    commit_edge_candidate(&winner, timings);
                    if s_start < winner.speech_start && b_start < winner.book_start {
                        if let Some(other) = self.evaluate_edge_candidate(
                            speech_words,
                            s_start,
                            winner.speech_start,
                            b_start,
                            winner.book_start,
                            false,
                            cancel,
                        ) {
                            commit_edge_candidate(&other, timings);
                        }
                    }
                } else {
                    let winner = left.unwrap();
                    commit_edge_candidate(&winner, timings);
                    if winner.speech_end < s_end && winner.book_end < b_end {
                        if let Some(other) = self.evaluate_edge_candidate(
                            speech_words,
                            winner.speech_end,
                            s_end,
                            winner.book_end,
                            b_end,
                            true,
                            cancel,
                        ) {
                            commit_edge_candidate(&other, timings);
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_edge_candidate(
        &self,
        speech_words: &[SpeechWord],
        s_start: usize,
        s_end: usize,
        b_start: usize,
        b_end: usize,
        anchor_at_end: bool,
        cancel: &CancellationToken,
    ) -> Option<EdgeCandidate> {
        let ds = s_end.saturating_sub(s_start);
        let db = b_end.saturating_sub(b_start);
        if ds == 0 || db == 0 {
            return None;
        }
        let s_len = ds.min(EDGE_WINDOW_WORDS.min(db + EDGE_SLACK_WORDS));
        let b_len = db.min(EDGE_WINDOW_WORDS.min(ds + EDGE_SLACK_WORDS));
        if s_len == 0 || b_len == 0 {
            return None;
        }
        let (s_from, s_to) = if anchor_at_end {
            (s_end - s_len, s_end)
        } else {
            (s_start, s_start + s_len)
        };
        let (b_from, b_to) = if anchor_at_end {
            (b_end - b_len, b_end)
        } else {
            (b_start, b_start + b_len)
        };

        let mut scratch: Vec<Option<WordTiming>> = vec![None; b_len];
        self.align_span(
            speech_words,
            s_from,
            s_to,
            b_from,
            b_to,
            &mut scratch,
            b_from,
            true,
            cancel,
        );

        let speech_span = |t: &WordTiming| -> Option<(usize, usize)> {
            let f = t.first_speech_idx?;
            let l = t.last_speech_idx?;
            (f >= s_from && l < s_to && f <= l).then_some((f, l))
        };

        if !anchor_at_end {
            let mut last_kept_book: isize = -1;
            let mut last_kept_first = s_from;
            let mut last_kept_last = s_from;
            let mut has_kept = false;
            let mut cut = false;
            for k in 0..b_len {
                let Some(t) = scratch[k] else {
                    continue;
                };
                if cut {
                    scratch[k] = None;
                    continue;
                }
                let Some((s_first, s_last)) = speech_span(&t) else {
                    scratch[k] = None;
                    cut = true;
                    continue;
                };
                let book_gap = (k as isize - last_kept_book - 1) as usize;
                let shared_span =
                    has_kept && s_first == last_kept_first && s_last == last_kept_last;
                let speech_gap_ok = if shared_span {
                    true
                } else if !has_kept {
                    s_first - s_from <= MAX_EDGE_ANCHOR_GAP
                } else {
                    s_first > last_kept_last && (s_first - last_kept_last - 1) <= MAX_EDGE_ANCHOR_GAP
                };
                if book_gap > MAX_EDGE_ANCHOR_GAP || !speech_gap_ok {
                    scratch[k] = None;
                    cut = true;
                } else {
                    last_kept_book = k as isize;
                    last_kept_first = s_first;
                    last_kept_last = s_last;
                    has_kept = true;
                }
            }
        } else {
            let mut next_kept_book = b_len;
            let mut next_kept_first = s_to;
            let mut next_kept_last = s_to;
            let mut has_kept = false;
            let mut cut = false;
            for k in (0..b_len).rev() {
                let Some(t) = scratch[k] else {
                    continue;
                };
                if cut {
                    scratch[k] = None;
                    continue;
                }
                let Some((s_first, s_last)) = speech_span(&t) else {
                    scratch[k] = None;
                    cut = true;
                    continue;
                };
                let book_gap = next_kept_book - k - 1;
                let shared_span =
                    has_kept && s_first == next_kept_first && s_last == next_kept_last;
                let speech_gap_ok = if shared_span {
                    true
                } else if !has_kept {
                    (s_to - 1).saturating_sub(s_last) <= MAX_EDGE_ANCHOR_GAP
                } else {
                    next_kept_first > s_last
                        && (next_kept_first - s_last - 1) <= MAX_EDGE_ANCHOR_GAP
                };
                if book_gap > MAX_EDGE_ANCHOR_GAP || !speech_gap_ok {
                    scratch[k] = None;
                    cut = true;
                } else {
                    next_kept_book = k;
                    next_kept_first = s_first;
                    next_kept_last = s_last;
                    has_kept = true;
                }
            }
        }

        let mut min_s = usize::MAX;
        let mut max_s = 0usize;
        let mut min_b = usize::MAX;
        let mut max_b = 0usize;
        let mut exact_content = 0usize;
        let mut exact_func = 0usize;
        let mut fuzzy_content = 0usize;
        let mut fuzzy_func = 0usize;
        for k in 0..b_len {
            let Some(t) = scratch[k] else {
                continue;
            };
            let Some((s_first, s_last)) = speech_span(&t) else {
                scratch[k] = None;
                continue;
            };
            let b_idx = b_from + k;
            min_s = min_s.min(s_first);
            max_s = max_s.max(s_last);
            min_b = min_b.min(b_idx);
            max_b = max_b.max(b_idx);
            let is_func = is_function_word(&self.book_words[b_idx].norm);
            if t.exact {
                if is_func {
                    exact_func += 1;
                } else {
                    exact_content += 1;
                }
            } else if is_func {
                fuzzy_func += 1;
            } else {
                fuzzy_content += 1;
            }
        }
        let total_matched = exact_content + exact_func + fuzzy_content + fuzzy_func;
        if total_matched == 0 || min_s > max_s || min_b > max_b {
            return None;
        }
        if total_matched == 1 && exact_content == 0 && fuzzy_content == 0 {
            return None;
        }
        let anchor_book_gap = if !anchor_at_end {
            min_b - b_from
        } else {
            (b_to - 1) - max_b
        };
        let anchor_speech_gap = if !anchor_at_end {
            min_s - s_from
        } else {
            (s_to - 1) - max_s
        };
        if total_matched == 1 && (anchor_book_gap > 1 || anchor_speech_gap > 1) {
            return None;
        }
        let score = exact_content as f64 * 2.0
            + exact_func as f64 * 0.6
            + fuzzy_content as f64 * 1.1
            + fuzzy_func as f64 * 0.3
            - anchor_book_gap as f64 * 0.35
            - anchor_speech_gap as f64 * 0.25;
        if score <= 0.0 {
            return None;
        }
        Some(EdgeCandidate {
            b_from,
            speech_start: min_s,
            speech_end: max_s + 1,
            book_start: min_b,
            book_end: max_b + 1,
            score,
            timings: scratch,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn align_span(
        &self,
        speech_words: &[SpeechWord],
        s_start: usize,
        s_end: usize,
        b_start: usize,
        b_end: usize,
        timings: &mut [Option<WordTiming>],
        timings_offset: usize,
        require_spelling_evidence: bool,
        cancel: &CancellationToken,
    ) {
        let n = s_end.saturating_sub(s_start);
        let m = b_end.saturating_sub(b_start);
        if n == 0 || m == 0 {
            return;
        }
        if n == m {
            let mut all_same = true;
            for k in 0..n {
                if speech_words[s_start + k].norm != self.book_words[b_start + k].norm {
                    all_same = false;
                    break;
                }
            }
            if all_same {
                for k in 0..n {
                    timings[b_start + k - timings_offset] = Some(WordTiming::from_speech(
                        s_start + k,
                        &speech_words[s_start + k],
                        true,
                    ));
                }
                return;
            }
        }

        let max_d = (n + m).min(MAX_MYERS_EDIT_DISTANCE);
        let Some(mut pairs) = self.myers_align_words(speech_words, s_start, n, b_start, m, max_d, cancel) else {
            self.greedy_band_align(
                speech_words,
                s_start,
                s_end,
                b_start,
                b_end,
                timings,
                timings_offset,
            );
            return;
        };

        self.prefer_contiguous_runs(&mut pairs, speech_words, s_start, b_start, b_end);

        let mut prev_s: isize = s_start as isize - 1;
        let mut prev_b: isize = b_start as isize - 1;
        for &(rel_s, rel_b) in &pairs {
            let s_idx = s_start + rel_s;
            let b_idx = b_start + rel_b;
            timings[b_idx - timings_offset] =
                Some(WordTiming::from_speech(s_idx, &speech_words[s_idx], true));
            self.fill_substitution_hunk(
                speech_words,
                (prev_s + 1) as usize,
                s_idx,
                (prev_b + 1) as usize,
                b_idx,
                timings,
                timings_offset,
                require_spelling_evidence,
            );
            prev_s = s_idx as isize;
            prev_b = b_idx as isize;
        }
        self.fill_substitution_hunk(
            speech_words,
            (prev_s + 1) as usize,
            s_end,
            (prev_b + 1) as usize,
            b_end,
            timings,
            timings_offset,
            require_spelling_evidence,
        );
    }

    fn sentence_break(&self, b: usize) -> bool {
        b == 0 || self.book_words[b].starts_block || self.book_words[b - 1].ends_sentence
    }

    fn prefer_contiguous_runs(
        &self,
        pairs: &mut [(usize, usize)],
        speech: &[SpeechWord],
        s_start: usize,
        b_start: usize,
        b_end: usize,
    ) {
        let run = |s: usize, b: usize, step: isize| -> usize {
            for k in 1..=8isize {
                let i = s as isize + k * step;
                let j = b as isize + k * step;
                if i < 0
                    || i >= speech.len() as isize
                    || j < 0
                    || j >= self.book_words.len() as isize
                {
                    return (k - 1) as usize;
                }
                let iu = i as usize;
                let ju = j as usize;
                let boundary = ju.max((j - step) as usize);
                if self.sentence_break(boundary) || speech[iu].norm != self.book_words[ju].norm {
                    return (k - 1) as usize;
                }
            }
            8
        };
        for p in (0..pairs.len()).rev() {
            let s = s_start + pairs[p].0;
            let b = b_start + pairs[p].1;
            let next = if p + 1 == pairs.len() {
                b_end
            } else {
                b_start + pairs[p + 1].1
            };
            if next <= b + 1 {
                continue;
            }
            let candidate = next - 1;
            if self.book_words[b].norm != self.book_words[candidate].norm {
                continue;
            }
            if run(s, candidate, 1) > run(s, b, -1) {
                pairs[p] = (s - s_start, candidate - b_start);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_substitution_hunk(
        &self,
        speech_words: &[SpeechWord],
        s_from: usize,
        s_to: usize,
        b_from: usize,
        b_to: usize,
        timings: &mut [Option<WordTiming>],
        timings_offset: usize,
        require_spelling_evidence: bool,
    ) {
        if s_from >= s_to || b_from >= b_to {
            return;
        }
        let s_count = s_to - s_from;
        let b_count = b_to - b_from;
        let first = &speech_words[s_from];
        let last = &speech_words[s_to - 1];
        let duration = last.end_sec - first.start_sec;
        let size = s_count.max(b_count);
        let smaller = s_count.min(b_count);
        if size > MAX_SUBSTITUTION_WORDS || size > smaller * 3 {
            self.rescue_local_words(
                speech_words,
                s_from,
                s_to,
                b_from,
                b_to,
                timings,
                timings_offset,
            );
            return;
        }
        let pauses: Vec<usize> = ((s_from + 1)..s_to)
            .filter(|&i| speech_pause(&speech_words[i - 1], &speech_words[i]))
            .collect();
        let breaks: Vec<usize> = ((b_from + 1)..b_to)
            .filter(|&j| self.sentence_break(j))
            .collect();
        let continuous = pauses.is_empty() && breaks.is_empty();
        let expanding_tag = b_count > s_count
            && (b_from..b_to).any(|j| is_dialogue_tag_word(&self.book_words[j].norm));
        let supported = if require_spelling_evidence {
            self.hunk_similarity(speech_words, s_from, s_to, b_from, b_to, true)
                >= MIN_JOIN_SIMILARITY
        } else if size <= 3 && s_count == b_count {
            true
        } else if expanding_tag {
            self.hunk_similarity(speech_words, s_from, s_to, b_from, b_to, false)
                >= MIN_JOIN_SIMILARITY
        } else if smaller == 1 {
            self.hunk_similarity(speech_words, s_from, s_to, b_from, b_to, true)
                >= MIN_JOIN_SIMILARITY
        } else if size <= 3 && duration >= 0.12 * b_count as f64 {
            true
        } else {
            self.hunk_similarity(speech_words, s_from, s_to, b_from, b_to, false)
                >= MIN_LONG_HUNK_SIMILARITY
        };

        let max_dur = 4.0_f64.max(b_count as f64 * 1.4);
        if !continuous || !supported || !(0.0..=max_dur).contains(&duration) {
            if smaller > 1 && (!continuous || !expanding_tag) {
                if let Some(split) = self.find_local_split(
                    speech_words,
                    s_from,
                    s_to,
                    b_from,
                    b_to,
                    &pauses,
                    &breaks,
                    supported,
                ) {
                    self.fill_substitution_hunk(
                        speech_words,
                        s_from,
                        split.speech,
                        b_from,
                        split.book,
                        timings,
                        timings_offset,
                        require_spelling_evidence,
                    );
                    self.fill_substitution_hunk(
                        speech_words,
                        split.speech,
                        s_to,
                        split.book,
                        b_to,
                        timings,
                        timings_offset,
                        require_spelling_evidence,
                    );
                    return;
                }
            }
            self.rescue_local_words(
                speech_words,
                s_from,
                s_to,
                b_from,
                b_to,
                timings,
                timings_offset,
            );
            return;
        }

        for k in 0..b_count {
            timings[b_from + k - timings_offset] = Some(if s_count == b_count {
                WordTiming::from_speech(s_from + k, &speech_words[s_from + k], false)
            } else {
                WordTiming::from_span(
                    s_from,
                    first,
                    s_to - 1,
                    last,
                    false,
                    first.start_sec + duration * k as f64 / b_count as f64,
                    first.start_sec + duration * (k + 1) as f64 / b_count as f64,
                )
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn find_local_split(
        &self,
        speech: &[SpeechWord],
        s_from: usize,
        s_to: usize,
        b_from: usize,
        b_to: usize,
        pauses: &[usize],
        breaks: &[usize],
        supported: bool,
    ) -> Option<Anchor> {
        let continuous = pauses.is_empty() && breaks.is_empty();
        let speech_cuts: Vec<usize> = if pauses.is_empty() {
            ((s_from + 1)..s_to).collect()
        } else {
            pauses.to_vec()
        };
        let book_cuts: Vec<usize> = if breaks.is_empty() {
            ((b_from + 1)..b_to).collect()
        } else {
            breaks.to_vec()
        };
        let mut best: Option<Anchor> = None;
        let mut best_score = f64::NEG_INFINITY;
        for &i in &speech_cuts {
            for &j in &book_cuts {
                let left = self.hunk_similarity(speech, s_from, i, b_from, j, true);
                let right = self.hunk_similarity(speech, i, s_to, j, b_to, true);
                if continuous && left.min(right) < 0.15 {
                    continue;
                }
                if !supported && (pauses.is_empty() || breaks.is_empty()) && left + right < 0.5 {
                    continue;
                }
                let balance = ((i - s_from) as f64 / (s_to - s_from) as f64
                    - (j - b_from) as f64 / (b_to - b_from) as f64)
                    .abs();
                let score = left + right - balance;
                if score > best_score {
                    best_score = score;
                    best = Some(Anchor { speech: i, book: j });
                }
            }
        }
        best
    }

    #[allow(clippy::too_many_arguments)]
    fn rescue_local_words(
        &self,
        speech: &[SpeechWord],
        s_from: usize,
        s_to: usize,
        b_from: usize,
        b_to: usize,
        timings: &mut [Option<WordTiming>],
        timings_offset: usize,
    ) {
        #[derive(Clone, Copy)]
        struct LocalHit {
            s: usize,
            b: usize,
            ds: usize,
            db: usize,
            similarity: f64,
        }

        let n = s_to.saturating_sub(s_from);
        let m = b_to.saturating_sub(b_from);
        if n == 0 || m == 0 || n.max(m) > EDGE_WINDOW_WORDS {
            return;
        }
        let mut score = vec![vec![0.0f64; m + 1]; n + 1];
        let mut hits: Vec<Vec<Option<LocalHit>>> = vec![vec![None; m + 1]; n + 1];

        for i in 1..=n {
            for j in 1..=m {
                let s = s_from + i - 1;
                let b = b_from + j - 1;
                score[i][j] = score[i - 1][j].max(score[i][j - 1]);

                let mut consider = |ds: usize, db: usize, spoken: &str, written: &str| {
                    let similarity = edit_similarity(spoken, written, false);
                    if similarity < MIN_JOIN_SIMILARITY
                        || (spoken.len().min(written.len()) < 3 && similarity < 0.65)
                    {
                        return;
                    }
                    let continues = i < n
                        && j < m
                        && !self.sentence_break(b + 1)
                        && edit_similarity(
                            &speech[s + 1].norm,
                            &self.book_words[b + 1].norm,
                            false,
                        ) >= 0.65;
                    let value = score[i - ds][j - db]
                        + similarity
                        - MIN_JOIN_SIMILARITY
                        + if continues { 0.15 } else { 0.0 };
                    if value > score[i][j] {
                        score[i][j] = value;
                        hits[i][j] = Some(LocalHit {
                            s: s + 1 - ds,
                            b: b + 1 - db,
                            ds,
                            db,
                            similarity,
                        });
                    }
                };

                let spoken = &speech[s].norm;
                let written = &self.book_words[b].norm;
                consider(1, 1, spoken, written);
                if i > 1 && !speech_pause(&speech[s - 1], &speech[s]) {
                    let joined = format!("{}{}", speech[s - 1].norm, spoken);
                    consider(2, 1, &joined, written);
                }
                if j > 1 && !self.sentence_break(b) && !self.book_words[b - 1].ends_clause {
                    let joined = format!("{}{}", self.book_words[b - 1].norm, written);
                    consider(1, 2, spoken, &joined);
                }
            }
        }

        let mut i = n;
        let mut j = m;
        let mut path = Vec::new();
        while i > 0 && j > 0 {
            if let Some(hit) = hits[i][j] {
                path.push(hit);
                i -= hit.ds;
                j -= hit.db;
            } else if score[i][j] == score[i - 1][j] {
                i -= 1;
            } else {
                j -= 1;
            }
        }

        let supports = |left: LocalHit, right: LocalHit| -> bool {
            let gap = left.b + left.db;
            left.s + left.ds == right.s
                && right.b >= gap
                && right.b - gap <= 1
                && speech[right.s].start_sec - speech[right.s - 1].end_sec <= 1.2
                && (gap == right.b || is_function_word(&self.book_words[gap].norm))
                && (gap..=right.b).all(|idx| !self.sentence_break(idx))
                && left.similarity + right.similarity >= 1.2
        };

        for (k, &hit) in path.iter().enumerate() {
            let paired = (k > 0 && supports(hit, path[k - 1]))
                || (k + 1 < path.len() && supports(path[k + 1], hit));
            let edge = (hit.s == s_from && hit.b == b_from)
                || (hit.s + hit.ds == s_to && hit.b + hit.db == b_to);
            if !paired {
                let minimum = if edge && m > 1 && n.max(m) <= MAX_SUBSTITUTION_WORDS {
                    MIN_JOIN_SIMILARITY
                } else if edge {
                    0.65
                } else {
                    0.8
                };
                if hit.similarity < minimum
                    || (hit.b..hit.b + hit.db)
                        .all(|idx| is_function_word(&self.book_words[idx].norm))
                {
                    continue;
                }
            }
            let first = &speech[hit.s];
            let last = &speech[hit.s + hit.ds - 1];
            let timing = WordTiming::from_span(
                hit.s,
                first,
                hit.s + hit.ds - 1,
                last,
                false,
                first.start_sec,
                last.end_sec,
            );
            for b in hit.b..hit.b + hit.db {
                timings[b - timings_offset] = Some(timing);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn myers_align_words(
        &self,
        speech_words: &[SpeechWord],
        s_start: usize,
        n: usize,
        b_start: usize,
        m: usize,
        max_d: usize,
        cancel: &CancellationToken,
    ) -> Option<Vec<(usize, usize)>> {
        let offset = max_d as isize;
        let width = 2 * max_d + 1;
        let mut v = vec![0isize; width];
        let mut trace: Vec<Vec<isize>> = Vec::with_capacity((max_d + 1).min(64));
        let mut found_d: Option<usize> = None;

        'search: for d in 0..=max_d {
            if (d & 31) == 0 && cancel.is_cancelled() {
                return None;
            }
            let mut snapshot = vec![0isize; 2 * d + 1];
            let di = d as isize;
            let mut k = -di;
            while k <= di {
                let x_start = if k == -di
                    || (k != di && v[(k - 1 + offset) as usize] < v[(k + 1 + offset) as usize])
                {
                    v[(k + 1 + offset) as usize]
                } else {
                    v[(k - 1 + offset) as usize] + 1
                };
                let mut x = x_start;
                let mut y = x - k;
                while x >= 0
                    && y >= 0
                    && (x as usize) < n
                    && (y as usize) < m
                    && speech_words[s_start + x as usize].norm
                        == self.book_words[b_start + y as usize].norm
                {
                    x += 1;
                    y += 1;
                }
                v[(k + offset) as usize] = x;
                snapshot[(k + di) as usize] = x;
                if x >= n as isize && y >= m as isize {
                    found_d = Some(d);
                    trace.push(snapshot);
                    break 'search;
                }
                k += 2;
            }
            trace.push(snapshot);
        }

        let found_d = found_d?;
        let mut matches = Vec::with_capacity(n.min(m));
        let mut x = n as isize;
        let mut y = m as isize;
        for d in (1..=found_d).rev() {
            let prev_v = &trace[d - 1];
            let prev_offset = (d - 1) as isize;
            let di = d as isize;
            let k = x - y;
            let prev_k = if k == -di
                || (k != di && prev_v[(k - 1 + prev_offset) as usize] < prev_v[(k + 1 + prev_offset) as usize])
            {
                k + 1
            } else {
                k - 1
            };
            let prev_x = prev_v[(prev_k + prev_offset) as usize];
            let prev_y = prev_x - prev_k;
            while x > prev_x && y > prev_y {
                x -= 1;
                y -= 1;
                matches.push((x as usize, y as usize));
            }
            x = prev_x;
            y = prev_y;
        }
        while x > 0 && y > 0 {
            x -= 1;
            y -= 1;
            matches.push((x as usize, y as usize));
        }
        matches.reverse();
        Some(matches)
    }

    #[allow(clippy::too_many_arguments)]
    fn greedy_band_align(
        &self,
        speech_words: &[SpeechWord],
        s_start: usize,
        s_end: usize,
        b_start: usize,
        b_end: usize,
        timings: &mut [Option<WordTiming>],
        timings_offset: usize,
    ) {
        let mut b_cursor = b_start;
        for s in s_start..s_end {
            let norm = &speech_words[s].norm;
            let limit = b_end.min(b_cursor + 12);
            for b in b_cursor..limit {
                if self.book_words[b].norm == *norm {
                    timings[b - timings_offset] =
                        Some(WordTiming::from_speech(s, &speech_words[s], true));
                    b_cursor = b + 1;
                    break;
                }
            }
        }
    }

    fn hunk_similarity(
        &self,
        speech_words: &[SpeechWord],
        s_from: usize,
        s_to: usize,
        b_from: usize,
        b_to: usize,
        local: bool,
    ) -> f64 {
        let mut s_text = String::new();
        for sw in &speech_words[s_from..s_to] {
            s_text.push_str(&sw.norm);
        }
        let mut b_text = String::new();
        for bw in &self.book_words[b_from..b_to] {
            b_text.push_str(&bw.norm);
        }
        let s_chars: Vec<char> = s_text.chars().collect();
        let b_chars: Vec<char> = b_text.chars().collect();
        if s_chars.len() < 2 || b_chars.len() < 2 {
            return if s_text == b_text { 1.0 } else { 0.0 };
        }
        let mut counts: HashMap<(char, char), usize> = HashMap::with_capacity(s_chars.len());
        let s_bigrams = s_chars.len() - 1;
        for i in 0..s_bigrams {
            *counts.entry((s_chars[i], s_chars[i + 1])).or_insert(0) += 1;
        }
        let mut overlap = 0usize;
        let b_bigrams = b_chars.len() - 1;
        for i in 0..b_bigrams {
            if let Some(rem) = counts.get_mut(&(b_chars[i], b_chars[i + 1]))
                && *rem > 0
            {
                overlap += 1;
                *rem -= 1;
            }
        }
        let dice = (2.0 * overlap as f64) / (s_bigrams + b_bigrams) as f64;
        if local {
            dice.max(edit_similarity(&s_text, &b_text, true))
        } else {
            dice
        }
    }

    fn emit_matches(
        &self,
        timings: &[Option<WordTiming>],
        segment_count: usize,
        speech: &[SpeechWord],
        final_pass: bool,
        rejected: Option<&[bool]>,
        cancel: &CancellationToken,
    ) -> SasayakiMatchData {
        let mut raw_matches = Vec::with_capacity(self.book_units.len());
        for (u_idx, unit) in self.book_units.iter().enumerate() {
            if (u_idx & 255) == 0 && cancel.is_cancelled() {
                break;
            }
            let unit_len = unit.word_end - unit.word_start;
            if unit_len == 0 {
                continue;
            }

            let mut cursor = unit.word_start;
            while cursor < unit.word_end {
                while cursor < unit.word_end && timings[cursor].is_none() {
                    cursor += 1;
                }
                if cursor >= unit.word_end {
                    break;
                }
                let first_timed = cursor;
                let mut last_timed = cursor;
                let mut timed_count = 0usize;
                let mut exact_count = 0usize;
                let mut gap_run = 0usize;
                let mut scan = cursor;
                while scan < unit.word_end {
                    if rejected.is_some_and(|r| r[scan]) {
                        break;
                    }
                    if let Some(t) = timings[scan] {
                        if gap_run > MAX_INTERIOR_OMITTED_WORDS
                            || (gap_run > 0 && self.starts_with_dialogue_tag(scan - gap_run, scan))
                        {
                            break;
                        }
                        gap_run = 0;
                        last_timed = scan;
                        timed_count += 1;
                        if t.exact {
                            exact_count += 1;
                        }
                    } else {
                        gap_run += 1;
                    }
                    scan += 1;
                }
                cursor = last_timed + 1;

                let span_end_limit = if scan >= unit.word_end {
                    unit.word_end
                } else {
                    last_timed + 1
                };
                let sub_len = span_end_limit - first_timed;
                if timed_count == 0 || sub_len == 0 {
                    continue;
                }
                if timed_count == 1 && is_function_word(&self.book_words[first_timed].norm) {
                    continue;
                }
                let first_t = timings[first_timed].unwrap();
                let last_t = timings[last_timed].unwrap();
                if unit_len <= 6
                    && self.starts_with_dialogue_tag(unit.word_start, unit.word_end)
                    && !self.book_words[unit.word_start].ends_clause
                {
                    if timed_count < 2 {
                        continue;
                    }
                    if exact_count == 0
                        && (timed_count < unit_len || last_t.end_sec - first_t.start_sec < 0.40 - 1e-9)
                    {
                        continue;
                    }
                }
                if exact_count == 0 {
                    if timed_count * 2 < sub_len {
                        continue;
                    }
                    if !has_local_exact_support(timings, first_timed, span_end_limit) {
                        continue;
                    }
                }

                let can_snap_head = first_timed > unit.word_start
                    && first_timed - unit.word_start <= EDGE_SNAP_WORDS
                    && (unit.word_start..first_timed).all(|i| !rejected.is_some_and(|r| r[i]))
                    && !self.starts_with_dialogue_tag(unit.word_start, first_timed);
                let emit_start_word = if can_snap_head {
                    unit.word_start
                } else {
                    first_timed
                };

                let trailing_untimed = (span_end_limit - 1) - last_timed;
                let can_snap_tail = trailing_untimed > 0
                    && trailing_untimed <= EDGE_SNAP_WORDS
                    && !self.book_words[last_timed].ends_clause
                    && !self.starts_with_dialogue_tag(last_timed + 1, span_end_limit);
                let emit_end_word = if can_snap_tail {
                    span_end_limit
                } else {
                    last_timed + 1
                };

                let lead_in = if emit_start_word == unit.word_start {
                    CUE_LEAD_IN_SEC
                } else {
                    0.06
                };
                let mut start_sec = (first_t.start_sec - lead_in).max(0.0);
                let raw_start = first_t.seg_raw_start_sec;
                if raw_start >= 0.0
                    && raw_start <= first_t.start_sec
                    && first_t.start_sec - raw_start <= 0.35
                {
                    start_sec = start_sec.min(raw_start);
                }
                let mut end_sec = (start_sec + MIN_CUE_DURATION_SEC).max(last_t.end_sec + CUE_TAIL_PAD_SEC);
                let raw_end = last_t.seg_raw_end_sec;
                if raw_end >= last_t.end_sec && raw_end - last_t.end_sec <= 0.35 {
                    end_sec = end_sec.max(raw_end);
                }

                let word_count = emit_end_word - emit_start_word;
                let max_reasonable_dur = 4.0_f64.max(2.5 + word_count as f64 * 1.1);
                if end_sec - start_sec > max_reasonable_dur {
                    let Some((ts, te)) = tighten_timed_bounds(timings, emit_start_word, emit_end_word) else {
                        continue;
                    };
                    start_sec = ts;
                    end_sec = te;
                    if end_sec <= start_sec || end_sec - start_sec > max_reasonable_dur * 1.5 {
                        continue;
                    }
                }

                let first_bw = &self.book_words[emit_start_word];
                let last_bw = &self.book_words[emit_end_word - 1];
                let match_start = first_bw.match_start;
                if last_bw.match_end <= match_start {
                    continue;
                }
                let match_length = last_bw.match_end - match_start;
                if match_start + match_length > unit.chapter_match_count {
                    continue;
                }

                let visible = &self.chapter_visibles[unit.chapter_visible_idx];
                let clean_text = self.extract_display_text(
                    visible,
                    emit_start_word,
                    emit_end_word,
                    unit.word_start,
                    unit.word_end,
                );
                if clean_text.is_empty() {
                    continue;
                }

                raw_matches.push(Cue {
                    item: SasayakiMatch {
                        id: format!("{}-{match_start}", unit.chapter_index),
                        start_time: start_sec,
                        end_time: end_sec,
                        text: clean_text,
                        chapter_index: unit.chapter_index,
                        start: match_start,
                        length: match_length,
                        times: None,
                    },
                    from: first_timed,
                    to: last_timed + 1,
                    exact: exact_count,
                    timed: timed_count,
                });
            }
        }

        raw_matches.sort_by(|a, b| {
            a.item
                .start_time
                .total_cmp(&b.item.start_time)
                .then_with(|| a.item.chapter_index.cmp(&b.item.chapter_index))
                .then_with(|| a.item.start.cmp(&b.item.start))
        });

        let mut out: Vec<Cue> = Vec::with_capacity(raw_matches.len());
        'candidates: for mut cue in raw_matches {
            let mut start = cue.item.start_time;
            let end = cue
                .item
                .end_time
                .max((start + MIN_CUE_DURATION_SEC).next_up());
            if !readable(&cue.item, start, end) {
                continue;
            }
            // Enforce monotonic chapter/offset order (no backward jump or overlapping DOM highlight).
            if let Some(prev) = out.last() {
                if cue.item.chapter_index < prev.item.chapter_index
                    || (cue.item.chapter_index == prev.item.chapter_index
                        && cue.item.start < prev.item.start + prev.item.length)
                {
                    continue;
                }
            }
            while let Some(prev) = out.last() {
                if prev.item.end_time <= start {
                    break;
                }
                let minimum = MIN_CUE_DURATION_SEC
                    .max(prev.item.text.chars().count() as f64 / MAX_CHARS_PER_SECOND);
                let cut = start.max((prev.item.start_time + minimum).next_up());
                let stronger =
                    prev.exact > cue.exact || (prev.exact == cue.exact && prev.timed > cue.timed);
                let allowance = if stronger || prev.timed > 1 {
                    MAX_OVERLAP_TRIM_SEC
                } else {
                    0.0
                };
                let latest = timings[cue.from].unwrap().start_sec + allowance;
                if cut <= prev.item.end_time.min(latest)
                    && readable(&prev.item, prev.item.start_time, cut)
                    && readable(&cue.item, cut, end)
                {
                    out.last_mut().unwrap().item.end_time = cut;
                    start = cut;
                    break;
                }
                if stronger {
                    continue 'candidates;
                }
                out.pop();
            }
            cue.item.start_time = start;
            cue.item.end_time = end;
            out.push(cue);
        }

        let mut matched_segs = vec![false; segment_count];
        for cue in &out {
            for w in cue.from..cue.to {
                let Some(timing) = timings[w] else {
                    continue;
                };
                if timing.first_seg_index < 0 || timing.last_seg_index < 0 {
                    continue;
                }
                let lo = timing.first_seg_index as usize;
                let hi = (timing.last_seg_index as usize).min(segment_count.saturating_sub(1));
                for flag in matched_segs.iter_mut().take(hi + 1).skip(lo) {
                    *flag = true;
                }
            }
        }
        let unmatched = count_unmatched_segments(speech, &matched_segs);

        SasayakiMatchData {
            matches: out.into_iter().map(|c| c.item).collect(),
            unmatched,
            partial: !final_pass,
            images: self.images.clone(),
        }
    }

    fn starts_with_dialogue_tag(&self, from_word: usize, to_word: usize) -> bool {
        if from_word >= to_word {
            return false;
        }
        for w in from_word..to_word.min(from_word + 2) {
            if is_dialogue_tag_word(&self.book_words[w].norm) {
                return true;
            }
        }
        false
    }

    fn extract_display_text(
        &self,
        visible: &str,
        emit_start_word: usize,
        emit_end_word: usize,
        unit_word_start: usize,
        unit_word_end: usize,
    ) -> String {
        let first_word = &self.book_words[emit_start_word];
        let last_word = &self.book_words[emit_end_word - 1];
        let left_bound = if emit_start_word > unit_word_start {
            self.book_words[emit_start_word - 1].vis_end
        } else if emit_start_word > 0
            && self.book_words[emit_start_word - 1].chapter_index == first_word.chapter_index
        {
            self.book_words[emit_start_word - 1].vis_end
        } else {
            0
        };
        let right_bound = if emit_end_word < unit_word_end {
            self.book_words[emit_end_word].vis_start
        } else if emit_end_word < self.book_words.len()
            && self.book_words[emit_end_word].chapter_index == last_word.chapter_index
        {
            self.book_words[emit_end_word].vis_start
        } else {
            visible.len()
        };

        let mut start_pos = first_word.vis_start;
        if left_bound < start_pos {
            for (rel_idx, ch) in visible[left_bound..start_pos].char_indices().rev() {
                if ch == '\n' || ch == '\r' {
                    break;
                }
                if is_opening_punctuation(ch) {
                    start_pos = left_bound + rel_idx;
                } else {
                    break;
                }
            }
        }

        let mut end_pos = last_word.vis_end;
        if end_pos < right_bound {
            for (rel_idx, ch) in visible[end_pos..right_bound].char_indices() {
                if ch == '\n' || ch == '\r' {
                    break;
                }
                if is_trailing_punctuation(ch) {
                    end_pos = last_word.vis_end + rel_idx + ch.len_utf8();
                } else {
                    break;
                }
            }
        }

        let raw = &visible[start_pos.min(visible.len())..end_pos.min(visible.len())];
        let mut out = String::with_capacity(raw.len());
        let mut last_was_space = true;
        for ch in raw.chars() {
            if matches!(ch, '\n' | '\r' | '\t' | ' ') {
                if !last_was_space {
                    out.push(' ');
                    last_was_space = true;
                }
            } else {
                out.push(ch);
                last_was_space = false;
            }
        }
        out.trim().to_string()
    }
}

struct EdgeCandidate {
    b_from: usize,
    speech_start: usize,
    speech_end: usize,
    book_start: usize,
    book_end: usize,
    score: f64,
    timings: Vec<Option<WordTiming>>,
}

fn commit_edge_candidate(candidate: &EdgeCandidate, timings: &mut [Option<WordTiming>]) {
    for (k, t) in candidate.timings.iter().enumerate() {
        if let Some(val) = t {
            timings[candidate.b_from + k] = Some(*val);
        }
    }
}

#[cfg(windows)]
fn run_local_acoustic_refiner(
    refiner: &LocalAcousticRefiner<'_>,
    plans: &[AcousticPlan],
    cancel: &CancellationToken,
) -> Vec<AcousticWordHit> {
    let mut hits = Vec::new();
    let total = plans.len();
    let started = Instant::now();
    for (index, plan) in plans.iter().enumerate() {
        if cancel.is_cancelled() {
            break;
        }
        if let Some(ref cb) = refiner.on_progress {
            let remaining = (index > 0).then(|| {
                started.elapsed().as_secs_f64() / index as f64 * (total - index) as f64
            });
            cb(index, total, remaining);
        }
        let Some(tokens) = refiner.model.token_ids(&plan.target.text) else {
            continue;
        };
        let encoded = encode_windows(
            &plan.windows,
            refiner.model.vocab_size(),
            FRAME_SHIFT_MS,
            |window| {
                if cancel.is_cancelled() {
                    return None;
                }
                let pcm = crate::transcriber::verdandi::read_normalized_window(
                    refiner.audio_path,
                    window.start_sample,
                    window.sample_count,
                )
                .ok()?;
                refiner.model.encode_pcm_to_log_probs(&pcm).ok().flatten()
            },
        );
        let Some((probs, frames)) = encoded else {
            continue;
        };
        if cancel.is_cancelled() {
            break;
        }
        let Some(aligned) = refiner.model.force_align(&probs, frames, &tokens, 0) else {
            continue;
        };
        let words = plan.target.aggregate(
            &aligned,
            plan.windows[0].origin_sec(),
            FRAME_SHIFT_MS,
            TIME_OFFSET_MS,
        );
        hits.extend(plan.gap.confirmed(&plan.target, &words));
    }
    if let Some(ref cb) = refiner.on_progress
        && !cancel.is_cancelled()
    {
        cb(total, total, Some(0.0));
    }
    hits
}

fn passes_coherence_gate(
    exact_book_words: usize,
    speech_word_count: usize,
    book_word_count: usize,
    final_pass: bool,
) -> bool {
    if exact_book_words == 0 {
        return false;
    }
    let reference_words = speech_word_count.min(book_word_count);
    if reference_words <= 12 {
        return exact_book_words >= 4.min(reference_words)
            && exact_book_words * 3 >= reference_words;
    }
    if final_pass {
        let min_exact = 8usize.max((reference_words as f64 * 0.08) as usize);
        exact_book_words >= min_exact
    } else {
        let min_exact = 6usize.max((reference_words as f64 * 0.06) as usize);
        exact_book_words >= min_exact
    }
}

fn is_consistent_pair(a: Anchor, b: Anchor) -> bool {
    if b.speech <= a.speech || b.book <= a.book {
        return false;
    }
    let ds = b.speech - a.speech;
    let db = b.book - a.book;
    if ds > 220 || db > 280 {
        return false;
    }
    let tol = 25usize.max((ds.max(db) as f64 * 0.45) as usize);
    db.abs_diff(ds) <= tol
}

fn longest_increasing_subsequence(
    hits: &[Anchor],
    cancel: &CancellationToken,
) -> Vec<Anchor> {
    let m = hits.len();
    let mut tail_indices = vec![0usize; m];
    let mut prev = vec![usize::MAX; m];
    let mut len = 0usize;
    for idx in 0..m {
        if (idx & 511) == 0 && cancel.is_cancelled() {
            return Vec::new();
        }
        let target_book = hits[idx].book;
        let mut lo = 0usize;
        let mut hi = len;
        while lo < hi {
            let mid = (lo + hi) >> 1;
            if hits[tail_indices[mid]].book < target_book {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo > 0 {
            prev[idx] = tail_indices[lo - 1];
        }
        tail_indices[lo] = idx;
        if lo == len {
            len += 1;
        }
    }
    if len == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(len);
    let mut cur = tail_indices[len - 1];
    while cur != usize::MAX {
        out.push(hits[cur]);
        cur = prev[cur];
    }
    out.reverse();
    out
}

fn speech_pause(left: &SpeechWord, right: &SpeechWord) -> bool {
    let threshold = if left.seg_index == right.seg_index {
        0.55
    } else {
        0.40
    };
    right.start_sec - left.end_sec >= threshold - 1e-9
}

fn edit_similarity(a: &str, b: &str, ordered_letters: bool) -> f64 {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let len = a_chars.len().max(b_chars.len());
    let min_len = a_chars.len().min(b_chars.len());
    if len == 0 {
        return 1.0;
    }
    if len > 32 || min_len * 2 < len {
        return 0.0;
    }
    let subsequence = ordered_letters && min_len >= 4;
    let mut row: Vec<usize> = (0..=b_chars.len()).collect();
    for (i, &ac) in a_chars.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, &bc) in b_chars.iter().enumerate() {
            let old = row[j + 1];
            row[j + 1] = if ac == bc {
                diagonal
            } else {
                let diag_cost = if subsequence { diagonal + 1 } else { diagonal };
                1 + diag_cost.min(old).min(row[j])
            };
            diagonal = old;
        }
    }
    let denom = if subsequence {
        a_chars.len() + b_chars.len()
    } else {
        len
    };
    1.0 - row[b_chars.len()] as f64 / denom as f64
}

fn readable(item: &SasayakiMatch, start: f64, end: f64) -> bool {
    let duration = end - start;
    duration >= MIN_CUE_DURATION_SEC
        && (item.text.chars().count() as f64 / duration) <= MAX_CHARS_PER_SECOND
}

fn has_local_exact_support(
    timings: &[Option<WordTiming>],
    word_start: usize,
    word_end: usize,
) -> bool {
    let lo = word_start.saturating_sub(12);
    let hi = (word_end + 12).min(timings.len());
    timings[lo..hi]
        .iter()
        .filter(|t| t.is_some_and(|w| w.exact))
        .count()
        >= 3
}

fn tighten_timed_bounds(
    timings: &[Option<WordTiming>],
    word_start: usize,
    word_end: usize,
) -> Option<(f64, f64)> {
    let list: Vec<WordTiming> = timings[word_start..word_end]
        .iter()
        .copied()
        .flatten()
        .collect();
    if list.is_empty() {
        return None;
    }
    let mut lo = 0usize;
    let mut hi = list.len() - 1;
    while lo < hi && list[lo + 1].start_sec - list[lo].end_sec > 1.5 {
        lo += 1;
    }
    while hi > lo && list[hi].start_sec - list[hi - 1].end_sec > 1.5 {
        hi -= 1;
    }
    let start = (list[lo].start_sec - CUE_LEAD_IN_SEC).max(0.0);
    let end = (start + MIN_CUE_DURATION_SEC).max(list[hi].end_sec + CUE_TAIL_PAD_SEC);
    Some((start, end))
}

fn count_unmatched_segments(speech: &[SpeechWord], matched: &[bool]) -> usize {
    let Some(first) = matched.iter().position(|&m| m) else {
        return 0;
    };
    let Some(last) = matched.iter().rposition(|&m| m) else {
        return 0;
    };
    let mut previous = -1i32;
    let mut unmatched = 0usize;
    for word in speech {
        let i = word.seg_index;
        if i != previous && i >= 0 {
            let iu = i as usize;
            if iu > first && iu < last && !matched[iu] {
                unmatched += 1;
            }
        }
        previous = i;
    }
    unmatched
}

fn extract_book_words(chapter_index: usize, visible: &str, out: &mut Vec<BookWord>) -> usize {
    let mut match_idx = 0usize;
    let mut saw_block_break = true;
    let mut norm_buf = String::with_capacity(24);
    let mut in_word = false;
    let mut word_match_start = 0usize;
    let mut word_match_end = 0usize;
    let mut word_vis_start = 0usize;
    let mut word_vis_end = 0usize;
    let mut word_starts_block = false;

    struct RawWord {
        norm: String,
        m_start: usize,
        m_end: usize,
        v_start: usize,
        v_end: usize,
        starts_block: bool,
    }
    let mut raw: Vec<RawWord> = Vec::with_capacity(visible.len() / 5 + 16);

    let commit = |in_word: &mut bool,
                  norm_buf: &mut String,
                  raw: &mut Vec<RawWord>,
                  m_start: usize,
                  m_end: usize,
                  v_start: usize,
                  v_end: usize,
                  starts_block: bool| {
        if !*in_word {
            return;
        }
        *in_word = false;
        if norm_buf.is_empty() {
            return;
        }
        raw.push(RawWord {
            norm: std::mem::take(norm_buf),
            m_start,
            m_end,
            v_start,
            v_end,
            starts_block,
        });
    };

    let mut iter = visible.char_indices().peekable();
    while let Some((i, ch)) = iter.next() {
        let next_pos = i + ch.len_utf8();
        if is_reader_matchable_char(ch) {
            if !in_word {
                in_word = true;
                word_match_start = match_idx;
                word_vis_start = i;
                word_starts_block = saw_block_break;
                saw_block_break = false;
            }
            for lc in ch.to_lowercase() {
                norm_buf.push(lc);
            }
            match_idx += 1;
            word_match_end = match_idx;
            word_vis_end = next_pos;
        } else {
            let is_apostrophe = matches!(ch, '\'' | '\u{2019}' | '\u{02BC}');
            let next_is_matchable = is_apostrophe
                && in_word
                && iter
                    .peek()
                    .is_some_and(|&(_, next_ch)| is_reader_matchable_char(next_ch));
            if next_is_matchable {
                word_vis_end = next_pos;
            } else {
                commit(
                    &mut in_word,
                    &mut norm_buf,
                    &mut raw,
                    word_match_start,
                    word_match_end,
                    word_vis_start,
                    word_vis_end,
                    word_starts_block,
                );
                if ch == '\n' {
                    saw_block_break = true;
                }
            }
        }
    }
    commit(
        &mut in_word,
        &mut norm_buf,
        &mut raw,
        word_match_start,
        word_match_end,
        word_vis_start,
        word_vis_end,
        word_starts_block,
    );

    let raw_count = raw.len();
    for w in 0..raw_count {
        let gap_start = raw[w].v_end;
        let gap_end = if w + 1 < raw_count {
            raw[w + 1].v_start
        } else {
            visible.len()
        };
        let norm = &raw[w].norm;
        let mut ends_sentence = false;
        let mut ends_clause = false;
        for ch in visible[gap_start..gap_end].chars() {
            match ch {
                '\n' | '!' | '?' | '\u{2026}' | '\u{2025}' => ends_sentence = true,
                '.' => {
                    if !is_abbreviation_word(
                        norm,
                        visible,
                        raw[w].v_start,
                        raw[w].v_end,
                        gap_start,
                        gap_end,
                    ) {
                        ends_sentence = true;
                    }
                }
                ',' | ';' | ':' | '\u{2014}' | '\u{2013}' | '\u{201D}' | '"' => {
                    ends_clause = true;
                }
                _ => {}
            }
        }
        out.push(BookWord {
            norm: match_key(norm),
            chapter_index,
            match_start: raw[w].m_start,
            match_end: raw[w].m_end,
            vis_start: raw[w].v_start,
            vis_end: raw[w].v_end,
            starts_block: raw[w].starts_block,
            ends_sentence: ends_sentence || (w + 1 == raw_count),
            ends_clause: ends_clause && !ends_sentence,
        });
    }
    match_idx
}

fn build_chapter_units(
    chapter_index: usize,
    chapter_visible_idx: usize,
    chapter_match_count: usize,
    words: &[BookWord],
    from_word: usize,
    to_word: usize,
    out: &mut Vec<BookUnit>,
) {
    let mut unit_start = from_word;
    for w in from_word..to_word {
        let at_end = w + 1 == to_word;
        let next_starts_block = !at_end && words[w + 1].starts_block;
        if words[w].ends_sentence || next_starts_block || at_end {
            emit_split_units(
                chapter_index,
                chapter_visible_idx,
                chapter_match_count,
                words,
                unit_start,
                w + 1,
                out,
            );
            unit_start = w + 1;
        }
    }
}

fn emit_split_units(
    chapter_index: usize,
    chapter_visible_idx: usize,
    chapter_match_count: usize,
    words: &[BookWord],
    start: usize,
    end: usize,
    out: &mut Vec<BookUnit>,
) {
    let len = end.saturating_sub(start);
    if len == 0 {
        return;
    }
    if len <= MAX_UNIT_WORDS {
        out.push(BookUnit {
            chapter_index,
            chapter_visible_idx,
            chapter_match_count,
            word_start: start,
            word_end: end,
        });
        return;
    }
    let mid = start + len / 2;
    let margin = MIN_SPLIT_WORDS.max(len / 4);
    let lo = start + margin;
    let hi = end.saturating_sub(margin);
    let mut best_split: Option<usize> = None;
    let mut best_dist = usize::MAX;
    for w in lo..hi {
        if words[w].ends_clause {
            let dist = (w + 1).abs_diff(mid);
            if dist < best_dist {
                best_dist = dist;
                best_split = Some(w + 1);
            }
        }
    }
    let cut = best_split
        .filter(|&c| c > start && c < end)
        .unwrap_or(mid);
    emit_split_units(
        chapter_index,
        chapter_visible_idx,
        chapter_match_count,
        words,
        start,
        cut,
        out,
    );
    emit_split_units(
        chapter_index,
        chapter_visible_idx,
        chapter_match_count,
        words,
        cut,
        end,
        out,
    );
}

fn extract_speech_words(
    segments: &[EnglishTranscribedSegment],
    cancel: &CancellationToken,
) -> Vec<SpeechWord> {
    let mut ordered: Vec<&EnglishTranscribedSegment> = segments.iter().collect();
    ordered.sort_by_key(|s| s.start_ms);

    let mut out = Vec::with_capacity(ordered.len() * 10);
    let mut norm_buf = String::with_capacity(24);

    for (seg_idx, seg) in ordered.iter().enumerate() {
        if (seg_idx & 127) == 0 && cancel.is_cancelled() {
            break;
        }
        if seg.tokens.is_empty() {
            continue;
        }
        let raw_start_sec = seg.raw_start_ms as f64 / 1000.0;
        let raw_end_sec = seg.raw_end_ms as f64 / 1000.0;
        let seg_end_sec = seg.end_ms as f64 / 1000.0;

        let mut in_word = false;
        let mut word_start_ms = 0i64;
        let mut word_last_tok_ms = 0i64;
        let mut word_explicit_end_ms = -1i64;

        let flush_word = |in_word: &mut bool,
                          norm_buf: &mut String,
                          word_start_ms: i64,
                          word_last_tok_ms: i64,
                          word_explicit_end_ms: &mut i64,
                          next_tok_ms: Option<i64>,
                          out: &mut Vec<SpeechWord>| {
            if !*in_word {
                return;
            }
            *in_word = false;
            if norm_buf.is_empty() {
                return;
            }
            let norm = std::mem::take(norm_buf);
            let start_sec = word_start_ms as f64 / 1000.0;
            let end_ms = if *word_explicit_end_ms > word_start_ms {
                seg.end_ms.min(*word_explicit_end_ms)
            } else {
                let fallback_end = seg.end_ms.min(word_last_tok_ms + 160);
                if let Some(next_ms) = next_tok_ms.filter(|&m| m > word_start_ms) {
                    fallback_end.min(next_ms)
                } else {
                    (word_last_tok_ms + ENCODER_FRAME_MS).max(seg.raw_end_ms.min(fallback_end))
                }
            };
            let end_sec = (start_sec + 0.04).max(seg_end_sec.min(end_ms as f64 / 1000.0));
            out.push(SpeechWord {
                norm: match_key(&norm),
                start_sec,
                end_sec,
                seg_raw_start_sec: raw_start_sec,
                seg_raw_end_sec: raw_end_sec,
                seg_index: seg_idx as i32,
            });
            *word_explicit_end_ms = -1;
        };

        for (ti, tok) in seg.tokens.iter().enumerate() {
            let tok_ms = seg.token_times_ms[ti];
            let tok_end_ms = seg
                .token_end_times_ms
                .as_ref()
                .and_then(|v| v.get(ti).copied())
                .unwrap_or(-1);
            if tok.is_empty() {
                continue;
            }
            for ch in tok.chars() {
                if is_reader_matchable_char(ch) {
                    if !in_word {
                        in_word = true;
                        word_start_ms = tok_ms;
                        word_explicit_end_ms = tok_end_ms;
                    } else if tok_end_ms > word_explicit_end_ms {
                        word_explicit_end_ms = tok_end_ms;
                    }
                    for lc in ch.to_lowercase() {
                        norm_buf.push(lc);
                    }
                    word_last_tok_ms = tok_ms;
                } else if matches!(ch, '\'' | '\u{2019}' | '\u{02BC}') && in_word {
                    word_last_tok_ms = tok_ms;
                    if tok_end_ms > word_explicit_end_ms {
                        word_explicit_end_ms = tok_end_ms;
                    }
                } else {
                    flush_word(
                        &mut in_word,
                        &mut norm_buf,
                        word_start_ms,
                        word_last_tok_ms,
                        &mut word_explicit_end_ms,
                        Some(tok_ms),
                        &mut out,
                    );
                }
            }
        }
        flush_word(
            &mut in_word,
            &mut norm_buf,
            word_start_ms,
            word_last_tok_ms,
            &mut word_explicit_end_ms,
            None,
            &mut out,
        );
    }
    out
}

fn build_unique_ngram_index(
    words: &[BookWord],
    n: usize,
    cancel: &CancellationToken,
) -> HashMap<u64, i32> {
    if words.len() < n {
        return HashMap::new();
    }
    let count = words.len() - n + 1;
    let mut map: HashMap<u64, i32> = HashMap::with_capacity((count * 4) / 3 + 16);
    for i in 0..count {
        if (i & 2047) == 0 && cancel.is_cancelled() {
            break;
        }
        let h = if n == 3 {
            ngram_hash3(&words[i].norm, &words[i + 1].norm, &words[i + 2].norm)
        } else {
            ngram_hash4(
                &words[i].norm,
                &words[i + 1].norm,
                &words[i + 2].norm,
                &words[i + 3].norm,
            )
        };
        map.entry(h)
            .and_modify(|existing| *existing = DUPLICATE_NGRAM)
            .or_insert(i as i32);
    }
    map
}

fn is_abbreviation_word(
    norm: &str,
    visible: &str,
    vis_start: usize,
    vis_end: usize,
    gap_start: usize,
    gap_end: usize,
) -> bool {
    if DOT_ABBREVIATIONS.contains(norm) {
        return true;
    }
    if norm.len() == 1
        && vis_start < vis_end
        && visible[vis_start..vis_end]
            .chars()
            .next()
            .is_some_and(char::is_uppercase)
        && gap_end < visible.len()
        && !visible[gap_start..gap_end].contains('\n')
    {
        return true;
    }
    if !norm.is_empty()
        && norm.bytes().all(|b| b.is_ascii_digit())
        && gap_end < visible.len()
        && gap_end == gap_start + 1
        && visible[gap_end..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
    {
        return true;
    }
    false
}

fn is_opening_punctuation(c: char) -> bool {
    matches!(
        c,
        '"' | '\u{201C}' | '\'' | '\u{2018}' | '(' | '[' | '\u{00AB}' | '\u{2014}' | '\u{2013}'
    )
}

fn is_trailing_punctuation(c: char) -> bool {
    matches!(
        c,
        '.' | '!'
            | '?'
            | ','
            | ';'
            | ':'
            | '\u{2026}'
            | '\u{2025}'
            | '"'
            | '\u{201D}'
            | '\''
            | '\u{2019}'
            | ')'
            | ']'
            | '\u{00BB}'
            | '\u{2014}'
            | '\u{2013}'
    )
}

fn hash_word(word: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for ch in word.chars() {
        h = (h ^ (ch as u64)).wrapping_mul(1099511628211);
    }
    h
}

fn ngram_hash3(w0: &str, w1: &str, w2: &str) -> u64 {
    let mut h = hash_word(w0);
    h = h.wrapping_mul(0x9e3779b97f4a7c15) ^ hash_word(w1);
    h = h.wrapping_mul(0x9e3779b97f4a7c15) ^ hash_word(w2);
    h
}

fn ngram_hash4(w0: &str, w1: &str, w2: &str, w3: &str) -> u64 {
    let h = ngram_hash3(w0, w1, w2);
    h.wrapping_mul(0x9e3779b97f4a7c15) ^ hash_word(w3)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_segment(start_ms: i64, words: &[&str], step_ms: i64) -> EnglishTranscribedSegment {
        let mut tokens = Vec::new();
        let mut times = Vec::new();
        let mut ends = Vec::new();
        for (i, &w) in words.iter().enumerate() {
            tokens.push(if i == 0 {
                w.to_string()
            } else {
                format!(" {w}")
            });
            let t = start_ms + i as i64 * step_ms;
            times.push(t);
            ends.push(t + step_ms - 40);
        }
        let end_ms = start_ms + words.len() as i64 * step_ms;
        EnglishTranscribedSegment {
            start_ms,
            end_ms,
            raw_start_ms: start_ms,
            raw_end_ms: end_ms,
            tokens,
            token_times_ms: times,
            token_end_times_ms: Some(ends),
        }
    }

    #[test]
    fn english_aligner_handles_contractions_uk_us_variants_and_numbers() {
        let html = r#"<html><body>
            <p>Mr. and Mrs. Dursley, of number 4, Privet Drive, were proud to say that they were perfectly normal, thank you very much.</p>
            <p>They didn&rsquo;t think they could bear it if anyone found out about the Potters, whose favourite colour was grey.</p>
        </body></html>"#;
        let cancel = CancellationToken::new();
        let aligner = EnglishAligner::from_html_chapters(vec![(1, html.to_string())], vec![], &cancel);
        let seg1 = make_segment(
            1000,
            &[
                "mister", "and", "missus", "dursley", "of", "number", "four", "privet", "drive",
                "were", "proud", "to", "say", "that", "they", "were", "perfectly", "normal",
                "thank", "you", "very", "much",
            ],
            250,
        );
        let seg2 = make_segment(
            7000,
            &[
                "they", "didnt", "think", "they", "could", "bear", "it", "if", "anyone", "found",
                "out", "about", "the", "potters", "whose", "favorite", "color", "was", "gray",
            ],
            250,
        );
        let result = aligner.align(
            &[seg1, seg2],
            true,
            #[cfg(windows)]
            None,
            &cancel,
        );
        assert!(!result.matches.is_empty());
        assert!(!result.partial);
        let covered: usize = result.matches.iter().map(|m| m.length).sum();
        let total = aligner.total_matchable_chars();
        let pct = covered as f64 / total as f64 * 100.0;
        assert!(pct > 95.0, "expected >95% coverage, got {pct:.1}%");
        // Verify monotonic non-overlapping timestamps and monotonic chapter offsets.
        for pair in result.matches.windows(2) {
            assert!(pair[0].end_time <= pair[1].start_time + 1e-9);
            assert!(
                pair[0].chapter_index < pair[1].chapter_index
                    || pair[0].start + pair[0].length <= pair[1].start
            );
        }
        assert!(result.matches[0].text.contains("Mr. and Mrs. Dursley"));
    }

    #[test]
    fn english_aligner_rejects_wrong_book() {
        let html = r#"<html><body>
            <p>Call me Ishmael. Some years ago, never mind how long precisely, having little or no money in my purse, and nothing particular to interest me on shore, I thought I would sail about a little and see the watery part of the world.</p>
            <p>It is a way I have of driving off the spleen and regulating the circulation whenever I find myself growing grim about the mouth.</p>
        </body></html>"#;
        let cancel = CancellationToken::new();
        let aligner = EnglishAligner::from_html_chapters(vec![(1, html.to_string())], vec![], &cancel);
        let wrong_seg = make_segment(
            1000,
            &[
                "quantum", "chromodynamics", "describes", "strong", "interactions", "between",
                "quarks", "and", "gluons", "inside", "atomic", "nuclei", "using", "nonabelian",
                "gauge", "fields", "across", "high", "energy", "collider", "experiments",
            ],
            300,
        );
        let result = aligner.align(
            &[wrong_seg],
            true,
            #[cfg(windows)]
            None,
            &cancel,
        );
        assert!(result.matches.is_empty(), "wrong book must produce 0 matches");
    }

    #[test]
    fn english_aligner_leaves_omitted_narrator_tag_untimed() {
        let html = r#"<html><body>
            <p>&ldquo;Good morning, Harry,&rdquo; said Hagrid cheerfully.</p>
            <p>&ldquo;Did you sleep well last night in the little hut on the rock?&rdquo;</p>
        </body></html>"#;
        let cancel = CancellationToken::new();
        let aligner = EnglishAligner::from_html_chapters(vec![(1, html.to_string())], vec![], &cancel);
        let seg1 = make_segment(1000, &["good", "morning", "harry"], 350);
        let seg2 = make_segment(
            3000,
            &[
                "did", "you", "sleep", "well", "last", "night", "in", "the", "little", "hut", "on",
                "the", "rock",
            ],
            250,
        );
        let result = aligner.align(
            &[seg1, seg2],
            true,
            #[cfg(windows)]
            None,
            &cancel,
        );
        assert!(!result.matches.is_empty());
        assert!(
            !result.matches[0].text.contains("said Hagrid"),
            "omitted narrator dialogue tag must not be snapped into cue: {:?}",
            result.matches[0].text
        );
    }

    #[test]
    #[ignore = "runs full Verdandi English transcription + alignment on local Harry Potter EPUB & M4B"]
    #[cfg(windows)]
    fn live_harry_potter_verdandi_benchmark() {
        use std::path::PathBuf;
        use std::time::Instant;
        use crate::pcm::{MonoReader, with_media_foundation};
        use crate::transcriber::verdandi::{
            MODEL_ID, VerdandiModel, install_model_into, isa_name, transcribe_file,
        };

        let appdata = PathBuf::from(std::env::var("APPDATA").expect("APPDATA"));
        let belldandy_dir = crate::migration::live_data_dir(&appdata);
        let hp_dir = belldandy_dir
            .join("Books")
            .join("1 - Harry Potter and the Philosopher's Stone");
        let epub_path = hp_dir.join("Harry Potter and the Philosopher's Stone.epub");
        assert!(epub_path.is_file(), "missing HP epub at {}", epub_path.display());

        let playback: crate::sasayaki::SasayakiPlayback =
            library::read_json(&hp_dir.join("sasayaki_playback.json"))
                .expect("missing HP sasayaki_playback.json");
        let audio_path = PathBuf::from(playback.audio_path.expect("missing audio_path"));
        assert!(audio_path.is_file(), "missing HP audio at {}", audio_path.display());

        let cancel = CancellationToken::new();
        let model_dir = belldandy_dir.join("Verdandi").join(MODEL_ID);
        let t_dl = Instant::now();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let pack_path = rt
            .block_on(install_model_into(model_dir, |_| {}, &cancel))
            .expect("Verdandi model download/verify failed");
        let dl_sec = t_dl.elapsed().as_secs_f64();

        let model = VerdandiModel::open(&pack_path).expect("VerdandiModel::open failed");
        eprintln!(
            "VERDANDI LOADED: isa={} quantized={} vocab={} dl={dl_sec:.2}s",
            isa_name(),
            model.is_quantized(),
            model.vocab_size()
        );

        let mime = crate::sasayaki::audio_mime(&audio_path);
        let duration = with_media_foundation(|| MonoReader::duration(&audio_path, mime))
            .expect("MonoReader::duration failed");
        eprintln!("HP AUDIO DURATION: {:.2}s ({:.2}h)", duration, duration / 3600.0);

        let t_asr = Instant::now();
        let mut all_segments = Vec::new();
        let mut next_pct_log = 10usize;
        transcribe_file(
            Arc::clone(&model),
            &audio_path,
            duration,
            0,
            None,
            2, // Maximum preset
            &cancel,
            |batch| {
                all_segments.extend(batch.segments);
                let pct = ((batch.through_seconds / duration) * 100.0) as usize;
                while pct >= next_pct_log {
                    let elapsed = t_asr.elapsed().as_secs_f64();
                    let rtf = batch.through_seconds / elapsed.max(1e-6);
                    eprintln!(
                        "  HP ASR progress: {next_pct_log}% ({:.0}s / {:.0}s) in {elapsed:.1}s ({rtf:.1}x RT), segs={}",
                        batch.through_seconds,
                        duration,
                        all_segments.len()
                    );
                    next_pct_log += 10;
                }
                Ok(())
            },
        )
        .expect("transcribe_file failed");
        let asr_sec = t_asr.elapsed().as_secs_f64();
        let rtf_speed = duration / asr_sec.max(1e-6);
        let total_words: usize = all_segments.iter().map(|s| s.tokens.len()).sum();
        eprintln!(
            "HP ASR DONE: {:.2}s ({:.1}x real-time) | segments={} words={}",
            asr_sec,
            rtf_speed,
            all_segments.len(),
            total_words
        );

        let t_align = Instant::now();
        let aligner = EnglishAligner::from_epub_path(&epub_path, &cancel)
            .expect("EnglishAligner::from_epub_path failed");
        let refiner = LocalAcousticRefiner {
            model: Arc::clone(&model),
            audio_path: &audio_path,
            on_progress: None,
        };
        let matched = aligner.align(&all_segments, true, Some(&refiner), &cancel);
        let align_sec = t_align.elapsed().as_secs_f64();

        let bookinfo: crate::library::BookInfo =
            library::read_json(&hp_dir.join("bookinfo.json")).expect("bookinfo.json");
        let covered_chars: usize = matched.matches.iter().map(|m| m.length).sum();
        let aligner_chars = aligner.total_matchable_chars();
        let pct_bookinfo = covered_chars as f64 / bookinfo.character_count as f64 * 100.0;
        let pct_aligner = covered_chars as f64 / aligner_chars as f64 * 100.0;

        eprintln!(
            "HP ALIGN DONE: {:.2}s | cues={} unmatched_segs={} | covered={}/{} ({:.2}% of bookinfo, {:.2}% of chapters) | images={}",
            align_sec,
            matched.matches.len(),
            matched.unmatched,
            covered_chars,
            bookinfo.character_count,
            pct_bookinfo,
            pct_aligner,
            matched.images.len(),
        );
        for (i, cue) in matched.matches.iter().take(5).enumerate() {
            eprintln!(
                "  cue[{i}]: id={} ch={} start={} len={} [{:.2}s..{:.2}s] {:?}",
                cue.id, cue.chapter_index, cue.start, cue.length, cue.start_time, cue.end_time, cue.text
            );
        }

        // Strict invariants
        assert!(!matched.partial);
        assert!(pct_bookinfo > 90.0, "expected >90% coverage of HP bookinfo, got {pct_bookinfo:.2}%");
        for pair in matched.matches.windows(2) {
            assert!(
                pair[0].end_time <= pair[1].start_time + 1e-9,
                "overlapping timestamps: {:?} vs {:?}",
                (pair[0].start_time, pair[0].end_time),
                (pair[1].start_time, pair[1].end_time)
            );
            assert!(
                pair[0].chapter_index < pair[1].chapter_index
                    || pair[0].start + pair[0].length <= pair[1].start,
                "non-monotonic DOM offsets: ch{}:{}..{} vs ch{}:{}",
                pair[0].chapter_index,
                pair[0].start,
                pair[0].start + pair[0].length,
                pair[1].chapter_index,
                pair[1].start
            );
        }
    }
}
