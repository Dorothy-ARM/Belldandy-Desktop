use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use rbook::Epub;
use regex::Regex;
use serde::{Deserialize, Serialize};
use tauri::AppHandle;
use tauri::http::{Request, Response, header::CONTENT_TYPE};

use crate::anki::SasayakiAudioFormat;
use crate::library;

const MATCH_FILE: &str = "sasayaki_match.json";
const PLAYBACK_FILE: &str = "sasayaki_playback.json";
const SEARCH_WINDOW: usize = 200;
const MAX_MISSES: usize = 4;
const CHUNK_SIZE: u64 = 4 * 1024 * 1024;

struct SasayakiCue {
    id: String,
    start_time: f64,
    end_time: f64,
    text: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SasayakiMatch {
    pub id: String,
    pub start_time: f64,
    pub end_time: f64,
    pub text: String,
    pub chapter_index: usize,
    pub start: usize,
    pub length: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub times: Option<Vec<Option<i64>>>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct SasayakiToken {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SasayakiImage {
    pub chapter_index: usize,
    pub image_index: usize,
    pub offset: usize,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SasayakiMatchData {
    pub matches: Vec<SasayakiMatch>,
    pub unmatched: usize,
    // Old and subtitle-based matches are treated as final.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    #[serde(default)]
    pub images: Vec<SasayakiImage>,
}

#[derive(Serialize)]
pub struct AudioChapter {
    start: f64,
    title: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default, rename_all = "camelCase")]
pub struct SasayakiPlayback {
    pub last_position: f64,
    pub delay: f64,
    pub rate: f32,
    pub volume: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified: Option<i64>,
}

impl Default for SasayakiPlayback {
    fn default() -> Self {
        SasayakiPlayback {
            last_position: 0.0,
            delay: 0.0,
            rate: 1.0,
            volume: 1.0,
            audio_path: None,
            modified: None,
        }
    }
}

fn parse_timestamp(timestamp: &str) -> f64 {
    let normalized = timestamp.replace(',', ".");
    let parts: Vec<&str> = normalized.trim().split(':').collect();
    let value = |index: usize| {
        parts
            .get(index)
            .and_then(|p| p.parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    value(0) * 3600.0 + value(1) * 60.0 + value(2)
}

fn parse_cues(data: &[u8]) -> Vec<SasayakiCue> {
    String::from_utf8_lossy(data)
        .replace("\r\n", "\n")
        .split("\n\n")
        .enumerate()
        .filter_map(|(index, block)| {
            let lines: Vec<&str> = block.split('\n').collect();
            if lines.len() < 3 {
                return None;
            }
            let (start, end) = lines[1].split_once("-->")?;
            Some(SasayakiCue {
                id: index.to_string(),
                start_time: parse_timestamp(start),
                end_time: parse_timestamp(end),
                text: lines[2..].iter().map(|s| s.trim()).filter(|s| !s.is_empty())
                    .collect::<Vec<_>>().join(" "),
            })
        })
        .collect()
}

pub(crate) fn find_text(source: &[char], text: &[char], start: usize, end: usize) -> Option<usize> {
    if end < text.len() {
        return None;
    }
    (start..=(end - text.len())).find(|&index| &source[index..index + text.len()] == text)
}

fn find_unique(source: &[char], text: &[char], start: usize) -> Option<usize> {
    let index = find_text(source, text, start, source.len())?;
    find_text(source, text, index + 1, source.len())
        .is_none()
        .then_some(index)
}

pub struct Chapter {
    pub(crate) chapter_index: usize,
    pub(crate) start: usize,
    pub(crate) length: usize,
}

impl Chapter {
    pub(crate) fn end(&self) -> usize {
        self.start + self.length
    }
}

pub struct Source {
    pub(crate) text: Vec<char>,
    pub(crate) sentence_ends: Vec<bool>,
    pub(crate) segment_ends: Vec<bool>,
    pub(crate) chapters: Vec<Chapter>,
    pub(crate) images: Vec<SasayakiImage>,
}

pub(crate) static RE_CHARACTER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("[{}]", library::CHARACTER_CLASS)).unwrap());
static RE_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)</?(?:p|div|h[1-6]|li|ul|ol|blockquote|section|article|table|tr|td|th|hr|br|img|image)\b[^>]*>").unwrap()
});
const SENTENCE_ENDERS: [char; 11] = [
    '。', '！', '？', '!', '?', '…', '」', '』', '「', '『', '（',
];
const SEGMENT_BREAKS: [char; 4] = ['、', ',', '，', '\u{2500}'];
const BLOCK_BREAK: char = '\u{1}';

fn flatten(html: &str) -> (Vec<char>, Vec<bool>, Vec<bool>) {
    let markup = library::strip(&RE_BLOCK.replace_all(library::body(html), "\u{1}"));
    let matches: Vec<_> = RE_CHARACTER.find_iter(&markup).collect();
    let mut text = Vec::with_capacity(matches.len());
    let mut sentence_ends = Vec::with_capacity(matches.len());
    let mut segment_ends = Vec::with_capacity(matches.len());
    for (index, found) in matches.iter().enumerate() {
        text.push(found.as_str().chars().next().unwrap());
        let gap_end = matches
            .get(index + 1)
            .map_or(markup.len(), |next| next.start());
        let gap = &markup[found.end()..gap_end];
        let sentence_end = gap
            .chars()
            .any(|c| SENTENCE_ENDERS.contains(&c) || c == BLOCK_BREAK)
            || (gap.starts_with('.') && crate::aligner::english_period(&markup, found.end()));
        sentence_ends.push(sentence_end);
        segment_ends.push(!sentence_end && gap.chars().any(|c| SEGMENT_BREAKS.contains(&c)));
    }
    (text, sentence_ends, segment_ends)
}

pub fn build_source(app: &AppHandle, id: &str) -> Result<Source, String> {
    let path =
        library::book_epub_path(app, id).ok_or_else(|| format!("Book {id} was not found"))?;
    let epub = Epub::open(path).map_err(|error| error.to_string())?;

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

    let mut source = Source {
        text: Vec::new(),
        sentence_ends: Vec::new(),
        segment_ends: Vec::new(),
        chapters: Vec::new(),
        images: Vec::new(),
    };
    for (spine_index, entry) in epub.spine().iter().enumerate() {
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
        if key.is_some_and(|key| {
            let path = key.to_lowercase();
            guide_toc.contains(&key)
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
            source.images.push(SasayakiImage {
                chapter_index: spine_index,
                image_index,
                offset: library::count_chars(&body[..offset]),
            });
        }

        let (text, sentence_ends, segment_ends) = flatten(&content);
        source.chapters.push(Chapter {
            chapter_index: spine_index,
            start: source.text.len(),
            length: text.len(),
        });
        source.text.extend(text);
        source.sentence_ends.extend(sentence_ends);
        source.segment_ends.extend(segment_ends);
    }
    Ok(source)
}

fn match_cues(source: Source, cues: &[SasayakiCue]) -> SasayakiMatchData {
    let mut candidates = Vec::new();
    for cue in cues.iter().take(15) {
        if cue.text.starts_with('＊') {
            continue;
        }
        let text: Vec<char> = library::filtered(&cue.text).chars().collect();
        if text.len() < 6 {
            continue;
        }
        if let Some(index) = find_text(&source.text, &text, 0, source.text.len()) {
            candidates.push(index);
        }
    }
    let mut start = 0;
    let mut best_votes = 0;
    for &candidate in &candidates {
        let votes = candidates
            .iter()
            .filter(|&&index| index >= candidate && index <= candidate + 2000)
            .count();
        if votes > best_votes {
            best_votes = votes;
            start = candidate;
        }
    }

    let mut matches: Vec<SasayakiMatch> = Vec::new();
    let mut unmatched = 0;
    let mut cursor = start;
    let mut misses = 0;

    for cue in cues {
        let chars: Vec<char> = library::filtered(&cue.text).chars().collect();
        if chars.is_empty() {
            unmatched += 1;
            continue;
        }

        if cue.text.starts_with('＊') && chars.len() < 5 {
            unmatched += 1;
            continue;
        }

        let mut found = find_text(
            &source.text,
            &chars,
            cursor,
            source.text.len().min(cursor + chars.len() + SEARCH_WINDOW),
        );
        if found.is_none() && misses >= MAX_MISSES && chars.len() >= 10 {
            found = find_unique(&source.text, &chars, cursor);
        }
        let Some(index) = found else {
            unmatched += 1;
            misses += 1;
            continue;
        };

        let end = index + chars.len();
        let range = source
            .chapters
            .iter()
            .find(|chapter| index >= chapter.start && index < chapter.end())
            .unwrap();
        if end > range.end() {
            unmatched += 1;
            misses += 1;
            continue;
        }

        cursor = end;
        misses = 0;
        matches.push(SasayakiMatch {
            id: cue.id.clone(),
            start_time: cue.start_time,
            end_time: cue.end_time,
            text: cue.text.clone(),
            chapter_index: range.chapter_index,
            start: index - range.start,
            length: chars.len(),
            times: None,
        });
    }

    SasayakiMatchData {
        matches,
        unmatched,
        partial: false,
        images: source.images,
    }
}

pub fn load_match(app: &AppHandle, id: &str) -> Option<SasayakiMatchData> {
    library::read_book_json(app, id, MATCH_FILE)
}

pub fn load_playback(app: &AppHandle, id: &str) -> Option<SasayakiPlayback> {
    load_sasayaki_playback(&library::book_dir(app, id)?)
}

pub fn load_sasayaki_playback(root: &Path) -> Option<SasayakiPlayback> {
    crate::sync::storage::wait_for_writes();
    library::read_json(&root.join(PLAYBACK_FILE))
}

pub fn save_sasayaki_playback(playback: &SasayakiPlayback, root: &Path) -> Result<(), String> {
    crate::sync::storage::save_json(root.join(PLAYBACK_FILE), playback.clone())
        .map_err(|error| error.to_string())
}

pub fn save_playback(playback: &mut SasayakiPlayback, root: &Path) -> Result<bool, String> {
    let stored = load_sasayaki_playback(root);
    let sync_changed = stored.as_ref().is_none_or(|stored| {
        stored.last_position != playback.last_position
            || stored.delay != playback.delay
            || stored.rate != playback.rate
    });
    playback.modified = if sync_changed {
        Some(library::now_ms())
    } else {
        stored.and_then(|stored| stored.modified)
    };
    save_sasayaki_playback(playback, root)?;
    Ok(sync_changed)
}

#[tauri::command(async)]
pub fn sasayaki_match(
    app: AppHandle,
    id: String,
    path: String,
) -> Result<SasayakiMatchData, String> {
    let data = fs::read(&path).map_err(|error| error.to_string())?;
    let cues = parse_cues(&data);
    let result = match_cues(build_source(&app, &id)?, &cues);
    let dir = library::book_dir(&app, &id).ok_or_else(|| format!("Book {id} was not found"))?;
    publish_match(&dir, &result, None)?;
    Ok(result)
}

pub(crate) const NO_MATCH: &str = "No matching passages found in this book";

fn should_publish(result: &SasayakiMatchData, saved: Option<&SasayakiMatchData>) -> Result<bool, String> {
    if result.matches.is_empty() {
        return Err(NO_MATCH.into());
    }
    let coverage = |data: &SasayakiMatchData| data.matches.iter().map(|m| m.length).sum::<usize>();
    Ok(!result.partial || saved.is_none_or(|old| {
        old.matches.is_empty() || (old.partial && coverage(result) > coverage(old))
    }))
}

pub(crate) fn publish_match(
    root: &Path, result: &SasayakiMatchData, audio: Option<String>,
) -> Result<(), String> {
    // Serialize the comparison with the same lock used by sync and the subtitle importer.
    let mut storage = crate::sync::storage::shared();
    let match_path = root.join(MATCH_FILE);
    let existing_raw = match fs::read(&match_path) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            return Err(format!(
                "Could not read existing match file before replacing: {err}"
            ));
        }
    };
    let previous: Option<SasayakiMatchData> = match existing_raw.as_deref() {
        Some(bytes) => serde_json::from_slice(bytes).ok(),
        None => None,
    };
    if !should_publish(result, previous.as_ref())? {
        return Ok(());
    }
    // Reliably preserve any existing non-partial match (or unparseable prior match file)
    // before overwriting; a backup failure blocks overwriting so prior work cannot be lost.
    if let Some(raw_bytes) = existing_raw.as_deref()
        && !raw_bytes.is_empty()
        && previous
            .as_ref()
            .is_none_or(|prev| !prev.partial && !prev.matches.is_empty())
    {
        crate::sync::storage::write_atomic(&root.join("sasayaki_match.prev.json"), raw_bytes)
            .map_err(|err| format!("Could not back up existing match before replacing: {err}"))?;
    }
    let folder = library::load_metadata_at(root).ok_or("Book metadata is missing")?.folder;
    storage.save_sasayaki_match(result, &folder, root).map_err(|e| e.to_string())?;
    if let Some(path) = audio {
        let mut playback = load_sasayaki_playback(root).unwrap_or_default();
        playback.audio_path = Some(path);
        save_sasayaki_playback(&playback, root)?;
    }
    Ok(())
}

#[tauri::command(async)]
pub fn sasayaki_load_match(app: AppHandle, id: String) -> Option<SasayakiMatchData> {
    load_match(&app, &id)
}

#[tauri::command(async)]
pub fn sasayaki_load_playback(app: AppHandle, id: String) -> Option<SasayakiPlayback> {
    load_playback(&app, &id)
}

#[tauri::command]
pub fn sasayaki_save_playback(app: AppHandle, id: String, mut playback: SasayakiPlayback) {
    let mut store = crate::sync::storage::shared();
    let Some(dir) = library::book_dir(&app, &id) else {
        return;
    };
    if save_playback(&mut playback, &dir) == Ok(true) {
        let folder = library::load_metadata_at(&dir).unwrap().folder;
        store.handle_book_change(&folder).ok();
    }
}

#[tauri::command(async)]
pub fn sasayaki_audio_chapters(app: AppHandle, id: String) -> Vec<AudioChapter> {
    audio_path(&app, &id)
        .filter(|path| audio_mime(path) == "audio/mp4")
        .and_then(|path| audio_chapters(&path))
        .unwrap_or_default()
}

fn find_atom(file: &mut File, start: u64, end: u64, kind: &[u8; 4]) -> Option<(u64, u64)> {
    let mut position = start;
    while position.checked_add(8)? <= end {
        let mut header = [0u8; 8];
        file.seek(SeekFrom::Start(position)).ok()?;
        file.read_exact(&mut header).ok()?;
        let mut body = position + 8;
        let size = match u32::from_be_bytes(header[..4].try_into().unwrap()) {
            0 => end - position,
            1 => {
                if body.checked_add(8)? > end {
                    return None;
                }
                let mut large = [0u8; 8];
                file.read_exact(&mut large).ok()?;
                body += 8;
                u64::from_be_bytes(large)
            }
            size => u64::from(size),
        };
        let header_len = body - position;
        if size < header_len {
            return None;
        }
        let atom_end = position.checked_add(size)?.min(end);
        if &header[4..] == kind {
            return Some((body, atom_end));
        }
        position = atom_end;
    }
    None
}

fn audio_chapters(path: &Path) -> Option<Vec<AudioChapter>> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let (start, end) = find_atom(&mut file, 0, len, b"moov")?;
    let (start, end) = find_atom(&mut file, start, end, b"udta")?;
    let (start, end) = find_atom(&mut file, start, end, b"chpl")?;
    let data = read_range(&mut file, start, end)?;

    let mut position = if *data.first()? == 0 { 4 } else { 8 };
    let count = *data.get(position)?;
    position += 1;
    (0..count)
        .map(|_| {
            let start = u64::from_be_bytes(data.get(position..position + 8)?.try_into().ok()?);
            let length = usize::from(*data.get(position + 8)?);
            let title = data.get(position + 9..position + 9 + length)?;
            position += 9 + length;
            Some(AudioChapter {
                start: start as f64 / 10_000_000.0,
                title: String::from_utf8_lossy(title).into_owned(),
            })
        })
        .collect()
}

pub(crate) fn audio_path(app: &AppHandle, id: &str) -> Option<PathBuf> {
    let path = PathBuf::from(load_playback(app, id)?.audio_path?);
    path.is_file().then_some(path)
}

pub(crate) fn audio_mime(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("mp3") => "audio/mpeg",
        _ => "audio/mp4",
    }
}

fn parse_range(value: &str, len: u64) -> Option<(u64, u64)> {
    let last = len.checked_sub(1)?;
    let (unit, spec) = value.trim().split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") { return None; }
    let (start, end) = spec.split_once('-')?;
    let number = |s: &str| {
        if !s.bytes().all(|c| c.is_ascii_digit()) { return None; }
        s.parse::<u64>().ok()
    };
    if start.is_empty() {
        let suffix = number(end)?;
        return (suffix > 0).then_some((len.saturating_sub(suffix.min(CHUNK_SIZE)), last));
    }
    let start = number(start)?;
    let end = if end.is_empty() { last } else { number(end)?.min(last) };
    (start <= end).then_some((start, end.min(start.saturating_add(CHUNK_SIZE - 1))))
}

pub fn audiobook_protocol(app: &AppHandle, request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    let not_found = || Response::builder().status(404).body(Vec::new()).unwrap();
    let id = request.uri().path().trim_start_matches('/');
    if let Some(id) = id.strip_suffix("/cover") {
        let Some((mime, cover)) = audio_path(app, id).and_then(|path| audio_cover(&path)) else {
            return not_found();
        };
        return Response::builder()
            .header(CONTENT_TYPE, mime)
            .header("Access-Control-Allow-Origin", "*")
            .body(cover)
            .unwrap();
    }
    let Some(path) = audio_path(app, id) else {
        return not_found();
    };
    let Ok(file) = File::open(&path) else { return not_found() };
    let Ok(metadata) = file.metadata() else { return not_found() };
    audio_response(&request, file, metadata.len(), audio_mime(&path))
}

fn audio_response(
    request: &Request<Vec<u8>>, mut file: File, len: u64, mime: &str,
) -> Response<Vec<u8>> {
    let mut response = Response::builder()
        .header(CONTENT_TYPE, mime)
        .header("Access-Control-Allow-Origin", "*")
        .header("Accept-Ranges", "bytes");
    let mut ranges = request.headers().get_all("Range").iter();
    let (start, size) = if let Some(header) = ranges.next() {
        let range = header.to_str().ok().and_then(|s| parse_range(s, len));
        let Some((start, end)) = range.filter(|_| ranges.next().is_none()) else {
            return response.status(416)
                .header("Content-Range", format!("bytes */{len}"))
                .body(Vec::new()).unwrap();
        };
        response = response.status(206)
            .header("Content-Range", format!("bytes {start}-{end}/{len}"));
        (start, end - start + 1)
    } else if len > CHUNK_SIZE && request.method() != "HEAD" {
        response = response.status(206)
            .header("Content-Range", format!("bytes 0-{}/{len}", CHUNK_SIZE - 1));
        (0, CHUNK_SIZE)
    } else {
        (0, len)
    };
    response = response.header("Content-Length", size);
    if request.method() == "HEAD" {
        return response.body(Vec::new()).unwrap();
    }
    let mut body = vec![0; size as usize];
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_exact(&mut body).is_err() {
        return Response::builder().status(404).body(Vec::new()).unwrap();
    }
    response.body(body).unwrap()
}

fn expand_cue(data: &SasayakiMatchData, cue: &SasayakiMatch, sentence: &str) -> (f64, f64) {
    const MAX_GAP_SECS: f64 = 15.0;
    const MAX_SPAN_SECS: f64 = 45.0;

    let cues: Vec<&SasayakiMatch> = data
        .matches
        .iter()
        .filter(|item| item.chapter_index == cue.chapter_index)
        .collect();
    let Some(index) = cues.iter().position(|item| item.id == cue.id) else {
        return (cue.start_time, cue.end_time);
    };

    let filtered_sentence = library::filtered(sentence);
    let anchor = library::filtered(&cue.text);
    if filtered_sentence.is_empty() || anchor.is_empty() {
        return (cue.start_time, cue.end_time);
    }

    // Try every occurrence of the anchor cue inside the normalized sentence (handles repeated
    // short anchor cues like "はい。はい。"), picking the placement with maximum matched coverage.
    let mut best: Option<(usize, usize, usize)> = None; // (covered_bytes, start_idx, end_idx)
    for (anchor_pos, _) in filtered_sentence.match_indices(&anchor) {
        let mut prefix_end = anchor_pos;
        let mut suffix_start = anchor_pos + anchor.len();
        let mut start = index;
        let mut end = index;
        let mut covered = anchor.len();

        while start > 0 && prefix_end > 0 {
            let candidate = cues[start - 1];
            let gap = cues[start].start_time - candidate.end_time;
            if gap > MAX_GAP_SECS || (cues[end].end_time - candidate.start_time) > MAX_SPAN_SECS {
                break;
            }
            let prev = library::filtered(&candidate.text);
            if prev.is_empty() {
                break;
            }
            let remaining_prefix = &filtered_sentence[..prefix_end];
            let Some(pos) = remaining_prefix.rfind(&prev) else {
                break;
            };
            if prefix_end.saturating_sub(pos + prev.len()) > 6 {
                break;
            }
            prefix_end = pos;
            covered += prev.len();
            start -= 1;
        }

        while end + 1 < cues.len() && suffix_start < filtered_sentence.len() {
            let candidate = cues[end + 1];
            let gap = candidate.start_time - cues[end].end_time;
            if gap > MAX_GAP_SECS || (candidate.end_time - cues[start].start_time) > MAX_SPAN_SECS {
                break;
            }
            let next = library::filtered(&candidate.text);
            if next.is_empty() {
                break;
            }
            let remaining_suffix = &filtered_sentence[suffix_start..];
            let Some(rel_pos) = remaining_suffix.find(&next) else {
                break;
            };
            if rel_pos > 6 {
                break;
            }
            suffix_start += rel_pos + next.len();
            covered += next.len();
            end += 1;
        }

        if best.is_none_or(|(best_cov, _, _)| covered > best_cov) {
            best = Some((covered, start, end));
        }
    }

    match best {
        Some((_, start, end)) => (cues[start].start_time, cues[end].end_time),
        None => (cue.start_time, cue.end_time),
    }
}

pub fn cue_sentence_audio(
    app: &AppHandle,
    id: &str,
    cue_id: &str,
    sentence: Option<&str>,
    format: SasayakiAudioFormat,
    include_cue: bool,
) -> Option<(Option<Vec<u8>>, Option<Vec<u8>>)> {
    let data = load_match(app, id)?;
    let cue = data.matches.iter().find(|item| item.id == cue_id)?;
    let playback = load_playback(app, id)?;
    let path = PathBuf::from(playback.audio_path?);
    if !path.is_file() {
        return None;
    }

    let clip = |(start, end): (f64, f64)| {
        let start = (start + playback.delay).max(0.0);
        let end = (end + playback.delay).max(start);
        encode_clip(&path, start, end, format)
    };
    let sentence_audio = sentence.and_then(|text| clip(expand_cue(&data, cue, text)));
    let cue_audio = if include_cue {
        clip((cue.start_time, cue.end_time))
    } else {
        None
    };
    Some((sentence_audio, cue_audio))
}

pub(crate) fn audio_cover(path: &Path) -> Option<(&'static str, Vec<u8>)> {
    let mut file = File::open(path).ok()?;
    let data = if audio_mime(path) == "audio/mp4" {
        mp4_cover(&mut file)?
    } else {
        id3_cover(&mut file)?
    };
    let mime = if data.starts_with(b"\x89PNG") {
        "image/png"
    } else {
        "image/jpeg"
    };
    Some((mime, data))
}

fn read_range(file: &mut File, start: u64, end: u64) -> Option<Vec<u8>> {
    let mut data = vec![0u8; end.checked_sub(start)? as usize];
    file.seek(SeekFrom::Start(start)).ok()?;
    file.read_exact(&mut data).ok()?;
    Some(data)
}

fn mp4_cover(file: &mut File) -> Option<Vec<u8>> {
    let len = file.metadata().ok()?.len();
    let (start, end) = find_atom(file, 0, len, b"moov")?;
    let (start, end) = find_atom(file, start, end, b"udta")?;
    let (start, end) = find_atom(file, start, end, b"meta")?;
    let (start, end) = find_atom(file, start + 4, end, b"ilst")?;
    let (start, end) = find_atom(file, start, end, b"covr")?;
    let (start, end) = find_atom(file, start, end, b"data")?;
    read_range(file, start + 8, end)
}

fn id3_cover(file: &mut File) -> Option<Vec<u8>> {
    let syncsafe = |bytes: &[u8]| {
        bytes
            .iter()
            .fold(0usize, |n, &byte| n << 7 | usize::from(byte & 0x7f))
    };
    let mut header = [0u8; 10];
    file.read_exact(&mut header).ok()?;
    if &header[..3] != b"ID3" {
        return None;
    }
    let mut tag = vec![0u8; syncsafe(&header[6..10])];
    file.read_exact(&mut tag).ok()?;

    let mut position = 0;
    while let Some(frame) = tag
        .get(position..position + 10)
        .filter(|frame| frame[0] != 0)
    {
        let size = if header[3] == 4 {
            syncsafe(&frame[4..8])
        } else {
            u32::from_be_bytes(frame[4..8].try_into().unwrap()) as usize
        };
        let body = tag.get(position + 10..position + 10 + size)?;
        if &frame[..4] == b"APIC" {
            let image = [&b"\xFF\xD8\xFF"[..], b"\x89PNG"]
                .iter()
                .filter_map(|signature| body.windows(signature.len()).position(|w| w == *signature))
                .min()?;
            return Some(body[image..].to_vec());
        }
        position += 10 + size;
    }
    None
}

fn encode_clip(path: &Path, start: f64, end: f64, format: SasayakiAudioFormat) -> Option<Vec<u8>> {
    let (mut samples, rate, mut channels) = crate::pcm::decode(path, start, end, audio_mime(path))?;
    if channels == 0 || channels > 2 || samples.is_empty() {
        return None;
    }
    if channels == 2 && samples.chunks_exact(2).all(|frame| frame[0] == frame[1]) {
        samples = samples.into_iter().step_by(2).collect();
        channels = 1;
    }
    match format {
        SasayakiAudioFormat::Mp3 => encode_mp3(&samples, rate, channels),
        SasayakiAudioFormat::Opus => encode_opus(&samples, rate, channels),
    }
}

fn encode_mp3(samples: &[i16], rate: u32, channels: usize) -> Option<Vec<u8>> {
    use mp3lame_encoder::{Builder, FlushGap, InterleavedPcm, MonoPcm, Quality, VbrMode};
    let mut builder = Builder::new()?;
    builder.set_num_channels(channels as u8).ok()?;
    builder.set_sample_rate(rate).ok()?;
    builder.set_vbr_mode(VbrMode::Mtrh).ok()?;
    builder.set_vbr_quality(Quality::Best).ok()?;
    builder.set_to_write_vbr_tag(true).ok()?;
    builder.set_quality(Quality::NearBest).ok()?;
    let mut encoder = builder.build().ok()?;

    let mut mp3 = Vec::with_capacity(mp3lame_encoder::max_required_buffer_size(samples.len()));
    if channels == 1 {
        encoder.encode_to_vec(MonoPcm(samples), &mut mp3).ok()?;
    } else {
        encoder
            .encode_to_vec(InterleavedPcm(samples), &mut mp3)
            .ok()?;
    }
    encoder.flush_to_vec::<FlushGap>(&mut mp3).ok()?;

    let mut tag = Vec::with_capacity(encoder.lame_tag_size());
    if encoder.lame_tag_encode_to_vec(&mut tag).is_some() && tag.len() <= mp3.len() {
        mp3[..tag.len()].copy_from_slice(&tag);
    }
    Some(mp3)
}

fn encode_opus(samples: &[i16], rate: u32, channels: usize) -> Option<Vec<u8>> {
    use ogg::{PacketWriteEndInfo, PacketWriter};
    use rubato::audioadapter_buffers::direct::InterleavedSlice;
    use rubato::{Fft, FixedSync, Resampler};

    const OPUS_RATE: u32 = 48000;
    const FRAME: usize = 960;

    let mut pcm: Vec<f32> = samples
        .iter()
        .map(|&sample| sample as f32 / 32768.0)
        .collect();
    if rate != OPUS_RATE {
        let frames = pcm.len() / channels;
        let input = InterleavedSlice::new(&pcm[..], channels, frames).ok()?;
        let mut resampler = Fft::<f32>::new(
            rate as usize,
            OPUS_RATE as usize,
            1024,
            channels,
            FixedSync::Input,
        )
        .ok()?;
        pcm = resampler
            .process_all(&input, frames, None)
            .ok()?
            .take_data();
    }

    let mode = if channels == 1 {
        opus::Channels::Mono
    } else {
        opus::Channels::Stereo
    };
    let mut encoder = opus::Encoder::new(OPUS_RATE, mode, opus::Application::Audio).ok()?;
    let pre_skip = encoder.get_lookahead().ok()? as usize;
    let length = pcm.len() / channels;
    let total = (length + pre_skip).div_ceil(FRAME) * FRAME;
    pcm.resize(total * channels, 0.0);

    let mut head = b"OpusHead\x01".to_vec();
    head.push(channels as u8);
    head.extend((pre_skip as u16).to_le_bytes());
    head.extend(rate.to_le_bytes());
    head.extend([0, 0, 0]);

    let vendor = b"Hoshi Reader";
    let mut tags = b"OpusTags".to_vec();
    tags.extend((vendor.len() as u32).to_le_bytes());
    tags.extend(vendor);
    tags.extend(0u32.to_le_bytes());

    let mut writer = PacketWriter::new(Vec::new());
    writer
        .write_packet(head, 0, PacketWriteEndInfo::EndPage, 0)
        .ok()?;
    writer
        .write_packet(tags, 0, PacketWriteEndInfo::EndPage, 0)
        .ok()?;

    let mut packet = vec![0u8; 4000];
    for (index, frame) in pcm.chunks(FRAME * channels).enumerate() {
        let len = encoder.encode_float(frame, &mut packet).ok()?;
        let position = (index + 1) * FRAME;
        let info = if position == total {
            PacketWriteEndInfo::EndStream
        } else {
            PacketWriteEndInfo::NormalPacket
        };
        let granule = position.min(pre_skip + length) as u64;
        writer
            .write_packet(packet[..len].to_vec(), 0, info, granule)
            .ok()?;
    }
    Some(writer.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_srt_keeps_all_text() {
        let cues = parse_cues("1\r\n00:00:01,000 --> 00:00:02,500\r\n One \r\ntwo\r\n三\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\n次".as_bytes());
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].text, "One two 三");
        assert_eq!(cues[0].end_time, 2.5);
        assert_eq!(cues[1].text, "次");
    }

    #[test]
    fn preserve_final_or_better_matches_and_reject_empty_alignment() {
        let result = |length, partial| -> SasayakiMatchData {
            serde_json::from_value(serde_json::json!({
                "unmatched": 0, "partial": partial, "matches": [{
                    "id":"1","startTime":0,"endTime":3,"text":"cue","chapterIndex":0,"start":0,"length":length
                }]
            })).unwrap()
        };
        let mut empty = result(0, false);
        empty.matches.clear();
        assert!(should_publish(&empty, None).is_err());
        let old = result(20, true);
        assert_eq!(should_publish(&result(10, true), Some(&old)), Ok(false));
        assert_eq!(should_publish(&result(20, true), Some(&old)), Ok(false));
        assert_eq!(should_publish(&result(21, true), Some(&old)), Ok(true));
        let legacy = serde_json::to_value(result(5, false)).unwrap();
        assert!(legacy.get("partial").is_none());
        let saved = serde_json::from_value(legacy).unwrap();
        assert_eq!(should_publish(&old, Some(&saved)), Ok(false));
        assert_eq!(should_publish(&result(10, false), Some(&old)), Ok(true));
    }

    #[test]
    fn ranges_support_suffix_and_cap_allocations() {
        assert_eq!(parse_range("bytes=-3", 10), Some((7, 9)));
        assert_eq!(parse_range("bytes=-20", 10), Some((0, 9)));
        assert_eq!(parse_range("bytes=8-100", 10), Some((8, 9)));
        assert_eq!(parse_range("bytes=4-", u64::MAX), Some((4, CHUNK_SIZE + 3)));
        assert_eq!(parse_range("bytes=0-999999999", 999999999), Some((0, CHUNK_SIZE - 1)));
        assert_eq!(parse_range("bytes=0-", 0), None);
    }

    #[test]
    fn range_protocol_returns_partial_or_416_without_falling_back() {
        let root = crate::profiles::TestRoot::new();
        fs::create_dir_all(&root.0).unwrap();
        let path = root.0.join("test.m4b");
        fs::write(&path, b"0123456789").unwrap();
        let serve = |request| audio_response(&request, File::open(&path).unwrap(), 10, "audio/mp4");
        let request = |s: &str| Request::builder().header("Range", s).body(vec![]).unwrap();
        let response = serve(request("bytes=-3"));
        assert_eq!(response.status(), 206);
        assert_eq!(response.headers()["Content-Range"], "bytes 7-9/10");
        assert_eq!(response.body(), b"789");
        assert_eq!(serve(Request::new(vec![])).status(), 200);
        for bad in ["bytes=10-", "bytes=4-3", "bytes=-0", "bytes=+1-2", "bytes=-",
                    "bytes=0-1,2-3", "items=1-3", "bytes=18446744073709551616-"] {
            let response = serve(request(bad));
            assert_eq!(response.status(), 416, "{bad}");
            assert_eq!(response.headers()["Content-Range"], "bytes */10");
            assert!(response.body().is_empty());
        }
    }

    #[test]
    fn flatten_distinguishes_sentence_stops_from_abbreviations_and_decimals() {
        let (text, ends, _) = flatten("<p>Mr. Lee saw Dr. Wu, e.g. at 3.14. He left. 次の文。終わり。</p>");
        let stops: Vec<_> = text.into_iter().zip(ends).filter_map(|(c, end)| end.then_some(c)).collect();
        assert_eq!(stops, ['4', 't', '文', 'り']);
    }

    #[test]
    fn expand_cue_matches_in_order_without_swallowing_repeated_short_lines() {
        let data: SasayakiMatchData = serde_json::from_value(serde_json::json!({
            "unmatched": 0,
            "matches": [
                {"id":"0","startTime":1.0,"endTime":2.0,"text":"はい。","chapterIndex":0,"start":0,"length":2},
                {"id":"1","startTime":3.0,"endTime":4.0,"text":"はい。","chapterIndex":0,"start":2,"length":2},
                {"id":"2","startTime":5.0,"endTime":7.0,"text":"商品は持ってきてある。","chapterIndex":0,"start":4,"length":10},
                {"id":"3","startTime":7.5,"endTime":9.0,"text":"時間を割いてもらえまいか？","chapterIndex":0,"start":14,"length":12}
            ]
        })).unwrap();
        // Expanding cue 2 with only cue 1 ("はい。") prepended must NOT swallow cue 0 ("はい。") too!
        let (s, e) = expand_cue(&data, &data.matches[2], "はい。商品は持ってきてある。時間を割いてもらえまいか？");
        assert_eq!((s, e), (3.0, 9.0));
        // Expanding cue 1 ("はい。") with cue 0 ("はい。") prepended must match BOTH cues!
        let (s2, e2) = expand_cue(&data, &data.matches[1], "はい。はい。");
        assert_eq!((s2, e2), (1.0, 4.0));
    }
}
