use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration as StdDuration, UNIX_EPOCH};

use chrono::{Datelike, Duration, Local, NaiveDate, TimeZone};
use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use tauri::AppHandle;
use unicode_normalization::UnicodeNormalization;

use crate::library;
use crate::statistics::{self, BookStatistics, ReadingDay};

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    path: PathBuf,
    len: u64,
    modified_ns: u128,
    wal_len: u64,
    wal_modified_ns: u128,
    journal_len: u64,
    journal_modified_ns: u128,
}

impl FileStamp {
    fn side_stamp(path: &Path, suffix: &str) -> (u64, u128) {
        let mut side = path.as_os_str().to_os_string();
        side.push(suffix);
        let meta = fs::metadata(PathBuf::from(side)).ok();
        let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let modified_ns = meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        (len, modified_ns)
    }

    fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        let modified_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let (wal_len, wal_modified_ns) = Self::side_stamp(path, "-wal");
        let (journal_len, journal_modified_ns) = Self::side_stamp(path, "-journal");
        Some(Self {
            path: path.to_path_buf(),
            len: meta.len(),
            modified_ns,
            wal_len,
            wal_modified_ns,
            journal_len,
            journal_modified_ns,
        })
    }
}

enum SnapshotConn {
    Direct(Connection),
    MemoryBackup(Connection),
}

impl SnapshotConn {
    /// Open a transactionally consistent read-only snapshot of a SQLite database:
    /// 1) Try a direct read-only snapshot transaction with a short 150ms busy timeout (zero copy
    ///    when the database is idle or in WAL mode).
    /// 2) If locked by an active writer (e.g. Anki Desktop or Fushi), use SQLite's Online Backup
    ///    API into an in-memory database (atomic across both WAL and rollback journal modes, with
    ///    bounded retries and zero temporary files on disk).
    fn open(src: &Path) -> Option<Self> {
        if !src.is_file() {
            return None;
        }
        if let Ok(conn) = Connection::open_with_flags(
            src,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            let _ = conn.busy_timeout(StdDuration::from_millis(150));
            let _ = conn.pragma_update(None, "query_only", true);
            if conn
                .execute_batch("BEGIN DEFERRED; SELECT 1 FROM sqlite_master LIMIT 1;")
                .is_ok()
            {
                return Some(Self::Direct(conn));
            }
        }
        let deadline = std::time::Instant::now() + StdDuration::from_secs(3);
        for attempt in 0..3 {
            if std::time::Instant::now() >= deadline {
                break;
            }
            if let Ok(src_conn) = Connection::open_with_flags(
                src,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ) {
                let _ = src_conn.busy_timeout(StdDuration::from_millis(200));
                if let Ok(mut mem_conn) = Connection::open_in_memory() {
                    let backup_ok = Backup::new(&src_conn, &mut mem_conn)
                        .map(|backup| {
                            let mut busy_streak = 0u32;
                            while std::time::Instant::now() < deadline {
                                match backup.step(512) {
                                    Ok(rusqlite::backup::StepResult::Done) => return true,
                                    Ok(rusqlite::backup::StepResult::More) => {
                                        busy_streak = 0;
                                    }
                                    Ok(
                                        rusqlite::backup::StepResult::Busy
                                        | rusqlite::backup::StepResult::Locked,
                                    ) => {
                                        busy_streak += 1;
                                        if busy_streak >= 40 {
                                            return false;
                                        }
                                        std::thread::sleep(StdDuration::from_millis(25));
                                    }
                                    Ok(_) | Err(_) => return false,
                                }
                            }
                            false
                        })
                        .unwrap_or(false);
                    if backup_ok {
                        let _ = mem_conn.pragma_update(None, "query_only", true);
                        return Some(Self::MemoryBackup(mem_conn));
                    }
                }
            }
            if attempt < 2 && std::time::Instant::now() < deadline {
                std::thread::sleep(StdDuration::from_millis(80));
            }
        }
        None
    }

    fn conn(&self) -> &Connection {
        match self {
            Self::Direct(c) | Self::MemoryBackup(c) => c,
        }
    }
}

impl Drop for SnapshotConn {
    fn drop(&mut self) {
        if let Self::Direct(conn) = self {
            let _ = conn.execute_batch("COMMIT;");
        }
    }
}

#[derive(Clone)]
struct FushiEvent {
    media_kind: &'static str, // "book" | "audiobook" | "video" | "game"
    media_key: String,
    title: String,
    language: &'static str, // "ja" | "en" | "other"
    start_at_ms: i64,
    fallback_date: Option<NaiveDate>,
    duration_sec: f64,
    chars: i64,
    is_hoshi_import: bool,
}

#[derive(Clone)]
struct FushiSnapshot {
    events: Vec<FushiEvent>,
    book_count: usize,
    video_count: usize,
    game_count: usize,
    english_events: usize,
    deduped_rows: usize,
}

#[derive(Clone)]
struct AnkiRevEvent {
    rev_ms: i64,
    sec: f64,
    lang: &'static str,
}

#[derive(Clone)]
struct AnkiMinedNote {
    nid_ms: i64,
    lang: &'static str,
    studied: bool,
    source: String,
}

#[derive(Clone)]
struct AnkiSnapshot {
    revs: Vec<AnkiRevEvent>,
    mined: Vec<AnkiMinedNote>,
}

static FUSHI_CACHE: LazyLock<Mutex<Option<(FileStamp, Arc<FushiSnapshot>)>>> =
    LazyLock::new(|| Mutex::new(None));
static ANKI_CACHE: LazyLock<Mutex<Option<(FileStamp, Arc<AnkiSnapshot>)>>> =
    LazyLock::new(|| Mutex::new(None));

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSourcesInfo {
    pub fushi_db_path: Option<String>,
    pub fushi_connected: bool,
    pub fushi_books: usize,
    pub fushi_videos: usize,
    pub fushi_games: usize,
    pub fushi_english_events: usize,
    pub anki_db_path: Option<String>,
    pub anki_connected: bool,
    pub anki_reviews: usize,
    pub anki_mined: usize,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReportSources {
    pub belldandy_books: usize,
    pub anki_db_path: Option<String>,
    pub fushi_db_path: Option<String>,
    pub anki_connected: bool,
    pub fushi_connected: bool,
    pub fushi_deduped_rows: usize,
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReportSummary {
    pub start_date: String,
    pub end_date: String,
    pub total_days: usize,
    pub total_hours: f64,
    pub daily_avg_min: f64,
    pub recent4w_avg_min: f64,
    pub peak_week_avg_min: f64,
    pub anki_hours: f64,
    pub reading_hours: f64,
    pub audiobook_hours: f64,
    pub video_hours: f64,
    pub game_hours: f64,
    pub total_chars: i64,
    pub avg_speed_cph: f64,
    pub total_mined: i64,
    pub studied_mined: i64,
    pub daily_avg_mined: f64,
    pub recent4w_avg_mined: f64,
    pub active_mining_days: usize,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WeeklyTimePoint {
    pub week_start: String,
    pub days: usize,
    pub anki: f64,
    pub reading: f64,
    pub audiobook: f64,
    pub video: f64,
    pub game: f64,
    pub total: f64,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CumulativeTimePoint {
    pub date: String,
    pub anki: f64,
    pub reading: f64,
    pub audiobook: f64,
    pub video: f64,
    pub game: f64,
    pub total: f64,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WeeklyMiningPoint {
    pub week_start: String,
    pub days: usize,
    pub ja: f64,
    pub en: f64,
    pub total: f64,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ReadingSpeedPoint {
    pub week_start: String,
    pub chars: i64,
    pub hours: f64,
    pub speed_cph: f64,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct MiningSourceStat {
    pub name: String,
    pub language: String,
    pub mined: i64,
    pub studied: i64,
    pub studied_pct: f64,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BookReportItem {
    pub title: String,
    pub language: String,
    pub hours: f64,
    pub chars: i64,
    pub speed_cph: f64,
    pub origin: String,
    pub media_kind: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct LearningReport {
    pub language: String,
    pub day_start_hour: i32,
    pub reset_minutes: i32,
    pub sources: ReportSources,
    pub summary: ReportSummary,
    pub weekly_time: Vec<WeeklyTimePoint>,
    pub cumulative_time: Vec<CumulativeTimePoint>,
    pub weekly_mining: Vec<WeeklyMiningPoint>,
    pub reading_speed: Vec<ReadingSpeedPoint>,
    pub mining_sources: Vec<MiningSourceStat>,
    pub top_books: Vec<BookReportItem>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ExportReportResult {
    pub path: String,
    pub opened: bool,
}

#[derive(Default, Clone)]
struct DailyBucket {
    anki_sec: f64,
    /// Total book/novel reading seconds (includes both text-only and audio-assisted reading).
    reading_sec: f64,
    /// Informational subset of `reading_sec` for books with attached audiobooks (never added twice).
    audiobook_sec: f64,
    video_sec: f64,
    game_sec: f64,
    chars: i64,
    speed_chars: i64,
    speed_sec: f64,
    mined_ja: i64,
    mined_en: i64,
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn ms_to_shifted_date_minutes(ms: i64, reset_minutes: i64) -> Option<NaiveDate> {
    let dt = Local.timestamp_millis_opt(ms).earliest()?;
    Some((dt - Duration::minutes(reset_minutes)).date_naive())
}

fn today_shifted_minutes(reset_minutes: i64) -> NaiveDate {
    (Local::now() - Duration::minutes(reset_minutes)).date_naive()
}

fn format_reset_time(reset_minutes: i32) -> String {
    let clamped = reset_minutes.clamp(0, 1439);
    format!("{:02}:{:02}", clamped / 60, clamped % 60)
}

fn classify_deck_language(deck_name: &str) -> Option<&'static str> {
    let lower = deck_name.to_lowercase();
    if lower.starts_with("english mining")
        || lower.starts_with("belldandy-oald")
        || lower.contains("lapis-en")
        || lower.contains("english")
    {
        return Some("en");
    }
    if lower == "lapis"
        || lower.starts_with("lapis::")
        || lower.contains("kaishi")
        || lower.contains("japanese")
        || lower.contains("日语")
        || lower.contains("日本語")
        || lower.contains("core2k")
        || lower.contains("jlpt")
    {
        return Some("ja");
    }
    None
}

fn is_mining_deck(deck_name: &str) -> bool {
    let lower = deck_name.to_lowercase();
    // Exclude premade decks such as Kaishi 1.5k or Belldandy-OALD from manual mining counts
    // (their review time is still counted via classify_deck_language).
    lower == "lapis"
        || lower.starts_with("lapis::")
        || lower == "lapis-en"
        || lower.starts_with("lapis-en::")
        || lower == "english mining"
        || lower.starts_with("english mining::")
}

fn matches_lang_filter(lang: &str, filter: &str) -> bool {
    filter == "all" || lang == filter
}

fn detect_anki_db() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    let portable_roots = [
        PathBuf::from(r"D:\anki rkwv\Anki Portable\Anki Portable Data"),
        PathBuf::from(r"D:\Anki Portable\Anki Portable Data"),
    ];
    for root in portable_roots {
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let db = entry.path().join("collection.anki2");
                if db.is_file() {
                    candidates.push(db);
                }
            }
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        let anki2 = PathBuf::from(appdata).join("Anki2");
        if let Ok(entries) = fs::read_dir(&anki2) {
            for entry in entries.flatten() {
                let db = entry.path().join("collection.anki2");
                if db.is_file() {
                    candidates.push(db);
                }
            }
        }
    }
    candidates.sort_by_key(|p| fs::metadata(p).and_then(|m| m.modified()).ok());
    candidates.pop()
}

fn detect_fushi_db() -> Option<PathBuf> {
    let mut candidates = vec![
        PathBuf::from(r"D:\RUANJIAN\hibiki的数据\documents\audiobooks\support\fushi.db"),
    ];
    if let Ok(user) = std::env::var("USERPROFILE") {
        let base = PathBuf::from(user);
        candidates.push(base.join(r"Documents\audiobooks\support\fushi.db"));
        candidates.push(base.join(r"Documents\Fushi\support\fushi.db"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn has_cjk_or_kana(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c as u32, 0x3040..=0x30FF | 0x4E00..=0x9FFF | 0x3400..=0x4DBF))
}

fn looks_like_english_title(title: &str) -> bool {
    if has_cjk_or_kana(title) {
        return false;
    }
    let lower = title.to_lowercase();
    // Anime release tags (BDrip / fansubs / Japanese romaji anime) are Japanese, not English
    const ANIME_MARKERS: &[&str] = &[
        "vcb-studio",
        "snow-raws",
        "dbd-raws",
        "sbsup",
        "sbsub",
        "ma10p",
        "jpn",
        "conan",
        "ririsa",
        "bdrip",
        "nced",
        "ncop",
        "toonsHub",
        "supermarket",
    ];
    if ANIME_MARKERS.iter().any(|m| lower.contains(&m.to_lowercase())) {
        return false;
    }
    title.chars().any(|c| c.is_ascii_alphabetic())
}

pub(crate) fn guess_book_language(title: &str, metadata_lang: Option<&str>) -> &'static str {
    if let Some(lang) = metadata_lang.map(str::trim).filter(|s| !s.is_empty()) {
        let primary = lang
            .split(['-', '_'])
            .next()
            .unwrap_or(lang)
            .to_ascii_lowercase();
        return match primary.as_str() {
            "en" | "eng" => "en",
            "ja" | "jp" | "jpn" => "ja",
            _ => "other",
        };
    }
    if has_cjk_or_kana(title) { "ja" } else { "en" }
}

fn classify_fushi_language(
    title: &str,
    media_key: &str,
    media_kind: &str,
    profile_id: i64,
    profile_langs: &HashMap<i64, String>,
    book_profile_map: &HashMap<String, i64>,
) -> &'static str {
    // 1. Explicit per-book profile override in Fushi (highest priority, e.g. Harry Potter -> eng)
    if let Some(&pid) = book_profile_map
        .get(media_key)
        .or_else(|| book_profile_map.get(title))
        && let Some(tag) = profile_langs.get(&pid)
    {
        let lang = guess_book_language(title, Some(tag));
        if lang != "other" {
            return lang;
        }
    }
    // 2. Explicit profile language on the study segment (respects user's English profile even for Chinese-titled items)
    if let Some(tag) = profile_langs.get(&profile_id) {
        let lang = guess_book_language(title, Some(tag));
        if lang == "en" {
            return "en";
        }
        if lang == "ja" {
            // Safeguard for English books accidentally opened under Japanese profile
            if (media_kind == "book" || media_kind == "audiobook") && looks_like_english_title(title) {
                return "en";
            }
            return "ja";
        }
    }
    // 3. Legacy profile_id = 1 / unmapped fallback: distinguish Japanese vs English by script & anime markers
    if has_cjk_or_kana(title) {
        return "ja";
    }
    if looks_like_english_title(title) {
        return "en";
    }
    if media_kind == "video" || media_kind == "game" || profile_id == 1 {
        return "ja";
    }
    "en"
}

fn clean_misc_source(raw: &str) -> Option<String> {
    let stripped = library::strip(raw)
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"");
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_string())
}

fn source_from_tags(tags: &str) -> Option<String> {
    const IGNORED: &[&str] = &[
        "hoshi",
        "fushi",
        "belldandy",
        "hibiki",
        "leech",
        "marked",
        "gsm",
        "yomitan",
        "yomichan",
        "asbplayer",
        "mpvacious",
        "lapis",
        "lapis-en",
        "mining",
        "ja",
        "en",
        "book",
        "video",
        "game",
        "audiobook",
    ];
    for raw in tags.split_whitespace() {
        let lower = raw.to_lowercase();
        if IGNORED.contains(&lower.as_str()) {
            continue;
        }
        let stripped = raw
            .split_once("::")
            .map(|(_, rest)| rest)
            .unwrap_or(raw)
            .trim();
        if stripped.is_empty() || IGNORED.contains(&stripped.to_lowercase().as_str()) {
            continue;
        }
        let readable = stripped.replace('_', " ");
        let readable = readable.trim();
        if !readable.is_empty() {
            return Some(readable.to_string());
        }
    }
    None
}

fn week_monday(date: NaiveDate) -> NaiveDate {
    let offset = date.weekday().num_days_from_monday() as i64;
    date - Duration::days(offset)
}

fn load_fushi_snapshot_cached(path: &Path) -> Option<Arc<FushiSnapshot>> {
    let stamp = FileStamp::of(path)?;
    {
        let cache = FUSHI_CACHE.lock().unwrap();
        if let Some((cached_stamp, snap)) = cache.as_ref()
            && *cached_stamp == stamp
        {
            return Some(Arc::clone(snap));
        }
    }
    let handle = SnapshotConn::open(path)?;
    let parsed = Arc::new(parse_fushi_snapshot(handle.conn())?);
    let mut cache = FUSHI_CACHE.lock().unwrap();
    *cache = Some((stamp, Arc::clone(&parsed)));
    Some(parsed)
}

fn parse_fushi_snapshot(conn: &Connection) -> Option<FushiSnapshot> {
    let mut active_profiles: HashSet<i64> = HashSet::new();
    if let Ok(mut stmt) = conn.prepare("SELECT id FROM profiles")
        && let Ok(rows) = stmt.query_map([], |row| row.get::<_, i64>(0))
    {
        for id in rows.flatten() {
            active_profiles.insert(id);
        }
    }

    let mut profile_langs: HashMap<i64, String> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT language_tag, profile_id FROM language_profiles")
        && let Ok(rows) = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
    {
        for (tag, pid) in rows.flatten() {
            profile_langs.insert(pid, tag);
        }
    }

    let mut book_profile_map: HashMap<String, i64> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT book_key, profile_id FROM book_profiles")
        && let Ok(rows) = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
    {
        for (key, pid) in rows.flatten() {
            book_profile_map.insert(key, pid);
        }
    }

    let mut audiobook_keys: HashSet<String> = HashSet::new();
    if let Ok(mut stmt) = conn.prepare("SELECT book_key FROM audiobooks")
        && let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0))
    {
        for key in rows.flatten() {
            audiobook_keys.insert(key);
        }
    }

    let mut tombstones: HashSet<(i64, String, String)> = HashSet::new();
    if let Ok(mut stmt) =
        conn.prepare("SELECT profile_id, media_kind, media_key FROM study_segment_tombstones")
        && let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
    {
        for item in rows.flatten() {
            tombstones.insert(item);
        }
    }

    let mut galgame_names: HashMap<String, (String, Option<String>)> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT id, name, custom_data_json, language FROM galgames")
        && let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0).unwrap_or_default(),
                row.get::<_, String>(1).unwrap_or_default(),
                row.get::<_, Option<String>>(2).ok().flatten(),
                row.get::<_, Option<String>>(3).ok().flatten(),
            ))
        })
    {
        for (gid, name, custom_json, lang) in rows.flatten() {
            let display_name = custom_json
                .as_deref()
                .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
                .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_string))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(name);
            galgame_names.insert(gid, (display_name, lang));
        }
    }

    let has_device_id = conn
        .prepare("PRAGMA table_info(study_segments)")
        .ok()
        .and_then(|mut s| {
            s.query_map([], |row| row.get::<_, String>(1))
                .ok()
                .map(|rows| rows.flatten().any(|col| col == "device_id"))
        })
        .unwrap_or(false);
    let query = if has_device_id {
        "SELECT media_kind, media_key, title, start_at, date_key, duration_ms, chars, profile_id, COALESCE(device_id, '') FROM study_segments"
    } else {
        "SELECT media_kind, media_key, title, start_at, date_key, duration_ms, chars, profile_id, '' FROM study_segments"
    };
    let mut stmt = conn.prepare(query).ok()?;
    let mut raw_rows: Vec<(String, String, String, i64, String, i64, i64, i64, String)> = Vec::new();
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0).unwrap_or_default(),
                row.get::<_, String>(1).unwrap_or_default(),
                row.get::<_, String>(2).unwrap_or_default(),
                row.get::<_, i64>(3).unwrap_or(0),
                row.get::<_, String>(4).unwrap_or_default(),
                row.get::<_, i64>(5).unwrap_or(0),
                row.get::<_, i64>(6).unwrap_or(0),
                row.get::<_, i64>(7).unwrap_or(0),
                row.get::<_, String>(8).unwrap_or_default(),
            ))
        })
        .ok()?;
    for item in rows {
        let Ok(row) = item else {
            return None;
        };
        raw_rows.push(row);
    }

    // Prioritize active profiles (e.g. profile 2/4) before legacy profile 1 so migration
    // duplicates keep the active profile's language metadata and are never double-counted.
    raw_rows.sort_by_key(|r| (!active_profiles.contains(&r.7), r.3));

    // Deduplicate legacy rows against active-profile rows 1-for-1 using stable canonical work key
    // + session signature (both timestamped rows within a 5s bucket and untimestamped rows matched
    // by date_key + canonical_key + duration + chars). Distinct repeated active sessions are never dropped.
    let mut active_sigs: HashMap<(String, String, String, i64, i64, i64), usize> = HashMap::new();
    let mut events: Vec<FushiEvent> = Vec::with_capacity(raw_rows.len());
    let mut deduped_rows = 0usize;
    let mut book_titles: HashSet<String> = HashSet::new();
    let mut video_titles: HashSet<String> = HashSet::new();
    let mut game_titles: HashSet<String> = HashSet::new();
    let mut english_events = 0usize;

    for (kind, media_key, title, start_at, date_key, dur_ms, chars, profile_id, device_id) in
        raw_rows
    {
        if tombstones.contains(&(profile_id, kind.clone(), media_key.clone())) {
            continue;
        }
        let normalized_kind: &'static str = match kind.as_str() {
            "book" => {
                if audiobook_keys.contains(&media_key) || audiobook_keys.contains(&title) {
                    "audiobook"
                } else {
                    "book"
                }
            }
            "audiobook" => "audiobook",
            "video" => "video",
            "game" => "game",
            _ => continue,
        };
        let canonical_title = if normalized_kind == "game" {
            galgame_names
                .get(&media_key)
                .map(|(n, _)| n.clone())
                .unwrap_or_else(|| title.clone())
        } else {
            title.clone()
        };
        let canonical_key = if normalized_kind == "game" && !media_key.is_empty() {
            format!("game/{media_key}")
        } else if media_key.is_empty() {
            canonical_title.clone()
        } else {
            media_key.clone()
        };
        let is_active_profile = active_profiles.contains(&profile_id);
        let time_bucket = if start_at > 0 { start_at / 5_000 } else { -1 };
        let sig_date = if start_at > 0 {
            String::new()
        } else {
            date_key.clone()
        };
        let sig = (
            kind.clone(),
            canonical_key.clone(),
            sig_date,
            time_bucket,
            dur_ms,
            chars,
        );
        if is_active_profile {
            *active_sigs.entry(sig).or_insert(0) += 1;
        } else if let Some(remaining) = active_sigs.get_mut(&sig)
            && *remaining > 0
        {
            *remaining -= 1;
            deduped_rows += 1;
            continue;
        }
        let lang = if normalized_kind == "game"
            && let Some((_, Some(g_lang))) = galgame_names.get(&media_key)
            && !g_lang.trim().is_empty()
        {
            guess_book_language(&canonical_title, Some(g_lang))
        } else {
            classify_fushi_language(
                &canonical_title,
                &media_key,
                normalized_kind,
                profile_id,
                &profile_langs,
                &book_profile_map,
            )
        };
        match normalized_kind {
            "book" | "audiobook" => {
                book_titles.insert(canonical_key.clone());
            }
            "video" => {
                video_titles.insert(canonical_key.clone());
            }
            "game" => {
                game_titles.insert(canonical_key.clone());
            }
            _ => {}
        }
        if lang == "en" {
            english_events += 1;
        }
        let fallback_date = NaiveDate::parse_from_str(&date_key, "%Y-%m-%d").ok();
        events.push(FushiEvent {
            media_kind: normalized_kind,
            media_key: canonical_key,
            title: canonical_title,
            language: lang,
            start_at_ms: start_at,
            fallback_date,
            duration_sec: (dur_ms.max(0) as f64) / 1000.0,
            chars: chars.max(0),
            is_hoshi_import: device_id == "import:hoshi",
        });
    }

    // Also load Fushi's galgame_sessions (real playtime in seconds; study_segments for games only records chars!)
    if let Ok(mut stmt) = conn.prepare(
        "SELECT gs.game_id, COALESCE(NULLIF(gs.game_title, ''), g.name, gs.game_id), gs.start_ms, gs.duration_seconds, gs.date_key, gs.profile_id, g.language FROM galgame_sessions gs LEFT JOIN galgames g ON g.id = gs.game_id",
    ) && let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0).unwrap_or_default(),
            row.get::<_, String>(1).unwrap_or_default(),
            row.get::<_, i64>(2).unwrap_or(0),
            row.get::<_, i64>(3).unwrap_or(0),
            row.get::<_, String>(4).unwrap_or_default(),
            row.get::<_, i64>(5).unwrap_or(0),
            row.get::<_, Option<String>>(6).ok().flatten(),
        ))
    }) {
        for (game_id, fallback_name, start_ms, dur_sec, date_key, profile_id, g_lang) in
            rows.flatten()
        {
            if dur_sec <= 0 {
                continue;
            }
            let display_name = galgame_names
                .get(&game_id)
                .map(|(n, _)| n.clone())
                .unwrap_or(fallback_name);
            let lang = match g_lang.as_deref() {
                Some(tag) if !tag.trim().is_empty() => guess_book_language(&display_name, Some(tag)),
                _ => classify_fushi_language(
                    &display_name,
                    &game_id,
                    "game",
                    profile_id,
                    &profile_langs,
                    &book_profile_map,
                ),
            };
            let canonical_key = format!("game/{game_id}");
            game_titles.insert(canonical_key.clone());
            if lang == "en" {
                english_events += 1;
            }
            events.push(FushiEvent {
                media_kind: "game",
                media_key: canonical_key,
                title: display_name,
                language: lang,
                start_at_ms: start_ms,
                fallback_date: NaiveDate::parse_from_str(&date_key, "%Y-%m-%d").ok(),
                duration_sec: dur_sec as f64,
                chars: 0,
                is_hoshi_import: false,
            });
        }
    }

    Some(FushiSnapshot {
        events,
        book_count: book_titles.len(),
        video_count: video_titles.len(),
        game_count: game_titles.len(),
        english_events,
        deduped_rows,
    })
}

fn load_anki_snapshot_cached(path: &Path) -> Option<Arc<AnkiSnapshot>> {
    let stamp = FileStamp::of(path)?;
    {
        let cache = ANKI_CACHE.lock().unwrap();
        if let Some((cached_stamp, snap)) = cache.as_ref()
            && *cached_stamp == stamp
        {
            return Some(Arc::clone(snap));
        }
    }
    let handle = SnapshotConn::open(path)?;
    let parsed = Arc::new(parse_anki_snapshot(handle.conn())?);
    let mut cache = ANKI_CACHE.lock().unwrap();
    *cache = Some((stamp, Arc::clone(&parsed)));
    Some(parsed)
}

fn parse_anki_snapshot(conn: &Connection) -> Option<AnkiSnapshot> {
    let mut deck_lang: HashMap<i64, &'static str> = HashMap::new();
    let mut mining_decks: HashMap<i64, &'static str> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT id, name FROM decks").ok()?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))
            .ok()?;
        for row in rows {
            let (did, raw_name) = row.ok()?;
            let name = raw_name.replace('\u{1f}', "::");
            if let Some(lang) = classify_deck_language(&name) {
                deck_lang.insert(did, lang);
                if is_mining_deck(&name) {
                    mining_decks.insert(did, lang);
                }
            }
        }
    }

    let mut card_deck: HashMap<i64, i64> = HashMap::new();
    let mut mining_note_info: HashMap<i64, (&'static str, bool)> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT id, nid, did, reps FROM cards").ok()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .ok()?;
        for row in rows {
            let (cid, nid, did, reps) = row.ok()?;
            card_deck.insert(cid, did);
            if let Some(&lang) = mining_decks.get(&did) {
                let entry = mining_note_info.entry(nid).or_insert((lang, false));
                if reps > 0 {
                    entry.1 = true;
                }
            }
        }
    }

    let mut misc_ord: HashMap<i64, usize> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT ntid, ord, name FROM fields")
        && let Ok(rows) = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?.max(0) as usize,
                row.get::<_, String>(2)?,
            ))
        })
    {
        for (ntid, ord, name) in rows.flatten() {
            if name.eq_ignore_ascii_case("MiscInfo") {
                misc_ord.insert(ntid, ord);
            }
        }
    }

    let mut revs: Vec<AnkiRevEvent> = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT id, cid, time FROM revlog").ok()?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .ok()?;
        for row in rows {
            let (rev_ms, cid, time_ms) = row.ok()?;
            let Some(&did) = card_deck.get(&cid) else {
                continue;
            };
            let Some(&lang) = deck_lang.get(&did) else {
                continue;
            };
            revs.push(AnkiRevEvent {
                rev_ms,
                sec: (time_ms.clamp(0, 60_000) as f64) / 1000.0,
                lang,
            });
        }
    }

    // Only materialize large `flds` text for notes belonging to mining decks!
    let mut mined: Vec<AnkiMinedNote> = Vec::with_capacity(mining_note_info.len());
    {
        let mut stmt = conn
            .prepare("SELECT id, mid, tags, flds FROM notes")
            .ok()?;
        let mut rows = stmt.query([]).ok()?;
        loop {
            let row = match rows.next() {
                Ok(Some(row)) => row,
                Ok(None) => break,
                Err(_) => return None,
            };
            let nid: i64 = row.get(0).ok()?;
            let Some(&(lang, studied)) = mining_note_info.get(&nid) else {
                continue;
            };
            let mid: i64 = row.get(1).ok()?;
            let tags: String = row.get(2).ok()?;
            let flds: String = row.get(3).ok()?;
            let source = misc_ord
                .get(&mid)
                .and_then(|&ord| flds.split('\u{1f}').nth(ord))
                .and_then(clean_misc_source)
                .or_else(|| source_from_tags(&tags))
                .unwrap_or_else(|| "未标注来源".to_string());
            mined.push(AnkiMinedNote {
                nid_ms: nid,
                lang,
                studied,
                source,
            });
        }
    }

    Some(AnkiSnapshot { revs, mined })
}

#[tauri::command(async)]
pub fn detect_external_sources(
    fushi_db_path: Option<String>,
    anki_db_path: Option<String>,
) -> ExternalSourcesInfo {
    let resolved_fushi = fushi_db_path
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(detect_fushi_db);
    let resolved_anki = anki_db_path
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(detect_anki_db);

    let mut info = ExternalSourcesInfo {
        fushi_db_path: resolved_fushi
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        anki_db_path: resolved_anki
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        ..Default::default()
    };

    if let Some(ref fp) = resolved_fushi
        && let Some(snap) = load_fushi_snapshot_cached(fp)
    {
        info.fushi_connected = true;
        info.fushi_books = snap.book_count;
        info.fushi_videos = snap.video_count;
        info.fushi_games = snap.game_count;
        info.fushi_english_events = snap.english_events;
    }

    if let Some(ref ap) = resolved_anki
        && let Some(snap) = load_anki_snapshot_cached(ap)
    {
        info.anki_connected = true;
        info.anki_reviews = snap.revs.len();
        info.anki_mined = snap.mined.len();
    }

    info
}

/// Expose deduplicated Fushi anime, galgame, audiobook, and English/JA reading history
/// as `BookStatistics` entries so Belldandy's Daily Goal & Daily Statistics include Fushi
/// without double-counting sessions already exported from Belldandy into Fushi!
#[tauri::command(async)]
pub fn load_fushi_statistics(
    app: AppHandle,
    reset_time: i64,
    fushi_db_path: Option<String>,
) -> Vec<BookStatistics> {
    let resolved_fushi = fushi_db_path
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(detect_fushi_db);
    let Some(fp) = resolved_fushi else {
        return Vec::new();
    };
    let Some(snap) = load_fushi_snapshot_cached(&fp) else {
        return Vec::new();
    };

    let mut belldandy_sessions_pool = collect_belldandy_sessions_pool(&app);

    // Group strictly by (media_kind, media_key, language) so Svelte keys are guaranteed unique
    // and games merge study_segments (chars) + galgame_sessions (duration) cleanly by game_id.
    type ItemKey = (&'static str, String, &'static str);
    // (reading_time, characters_read, speed_time, speed_characters)
    let mut grouped: HashMap<ItemKey, (String, BTreeMap<String, (f64, i64, f64, i64)>)> =
        HashMap::new();

    for ev in &snap.events {
        if ev.duration_sec <= 0.0 && ev.chars <= 0 {
            continue;
        }
        if matches!(ev.media_kind, "book" | "audiobook") {
            let title_key = normalized_book_merge_key(&ev.title);
            if consume_cross_source_duplicate(
                &mut belldandy_sessions_pool,
                &title_key,
                ev.language,
                ev.start_at_ms,
                ev.duration_sec,
                ev.chars,
                ev.is_hoshi_import,
            ) {
                continue;
            }
        }
        let date = if ev.start_at_ms > 0 {
            ms_to_shifted_date_minutes(ev.start_at_ms, reset_time)
        } else {
            ev.fallback_date
        };
        let Some(date) = date else {
            continue;
        };
        let date_key = date.format("%Y-%m-%d").to_string();
        let entry = grouped
            .entry((ev.media_kind, ev.media_key.clone(), ev.language))
            .or_insert_with(|| (ev.title.clone(), BTreeMap::new()));
        if !ev.title.trim().is_empty() {
            entry.0 = ev.title.clone();
        }
        let day_entry = entry.1.entry(date_key).or_insert((0.0, 0, 0.0, 0));
        day_entry.0 += ev.duration_sec;
        day_entry.1 += ev.chars;
        if matches!(ev.media_kind, "book" | "audiobook") && ev.chars > 0 && ev.duration_sec >= 10.0 {
            day_entry.2 += ev.duration_sec;
            day_entry.3 += ev.chars;
        }
    }

    grouped
        .into_iter()
        .map(|((kind, key, lang), (title, day_map))| {
            let days = day_map
                .into_iter()
                .filter(|(_, (sec, chars, _, _))| *sec > 0.0 || *chars > 0)
                .map(|(date_key, (reading_time, characters_read, speed_time, speed_characters))| {
                    ReadingDay {
                        date_key,
                        characters_read,
                        reading_time,
                        speed_characters,
                        speed_time,
                    }
                })
                .collect();
            BookStatistics {
                id: format!("fushi:{kind}:{lang}:{key}"),
                folder: String::new(),
                title,
                cover: false,
                is_deleted: false,
                book_language: Some(lang.to_string()),
                origin: Some("fushi".to_string()),
                media_kind: Some(kind.to_string()),
                days,
            }
        })
        .filter(|item| !item.days.is_empty())
        .collect()
}

#[derive(Default)]
struct BookAccum {
    title: String,
    sec: f64,
    chars: i64,
    speed_sec: f64,
    speed_chars: i64,
    from_belldandy: bool,
    from_fushi: bool,
    has_audio: bool,
    is_game: bool,
}

fn normalized_book_merge_key(title: &str) -> String {
    title.nfc().collect::<String>().trim().to_lowercase()
}

#[derive(Clone, Copy)]
struct SessionFingerprint {
    started_at_ms: i64,
    ended_at_ms: i64,
    duration_sec: f64,
    chars: i64,
    remaining_hoshi_sec: f64,
    remaining_hoshi_chars: i64,
}

fn collect_belldandy_sessions_pool(
    app: &AppHandle,
) -> HashMap<(String, String), Vec<SessionFingerprint>> {
    let mut pool: HashMap<(String, String), Vec<SessionFingerprint>> = HashMap::new();
    let mut dirs: Vec<(PathBuf, library::BookMetadata)> = library::book_dirs(app);
    if let Ok(entries) = fs::read_dir(statistics::archive_directory(app)) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(meta) = library::load_metadata_at(&path) {
                dirs.push((path, meta));
            }
        }
    }
    for (path, meta) in dirs {
        let title = library::display_title(&meta);
        let book_lang = guess_book_language(&title, meta.book_language.as_deref());
        let Ok(Some(sessions)) = statistics::load_readonly(&path) else {
            continue;
        };
        let title_key = normalized_book_merge_key(&title);
        for change in sessions.values() {
            let Some(session) = &change.value else {
                continue;
            };
            if session.started_at <= 0 || (session.reading_time <= 0.0 && session.characters_read <= 0) {
                continue;
            }
            let min_end = session
                .started_at
                .saturating_add((session.reading_time * 1000.0).round() as i64);
            let ended_at_ms = session.ended_at.max(min_end);
            pool.entry((title_key.clone(), book_lang.to_string()))
                .or_default()
                .push(SessionFingerprint {
                    started_at_ms: session.started_at,
                    ended_at_ms,
                    duration_sec: session.reading_time,
                    chars: session.characters_read,
                    remaining_hoshi_sec: session.reading_time,
                    remaining_hoshi_chars: session.characters_read,
                });
        }
    }
    pool
}

/// Cross-source session dedup:
/// 1) Exact 1-to-1 match on `(normalized_title, lang)` with start within ±2s, duration within ±1.5s,
///    and identical character count.
/// 2) Hourly-split `import:hoshi` dedup: Fushi splits cross-hour Hoshi sessions (including paused
///    sessions where `ended_at > started_at + reading_time`, e.g. 19:55–20:15 with 10 min active)
///    into separate hourly `study_segments` tagged `device_id='import:hoshi'`. Any `import:hoshi`
///    slice strictly contained inside `[started_at, ended_at]` whose duration and character count
///    fit within the remaining unconsumed session budget is deduplicated cleanly.
fn consume_cross_source_duplicate(
    pool: &mut HashMap<(String, String), Vec<SessionFingerprint>>,
    title_key: &str,
    lang: &str,
    start_at_ms: i64,
    duration_sec: f64,
    chars: i64,
    is_hoshi_import: bool,
) -> bool {
    if start_at_ms <= 0 {
        return false;
    }
    let Some(list) = pool.get_mut(&(title_key.to_string(), lang.to_string())) else {
        return false;
    };
    if let Some(pos) = list.iter().position(|fp| {
        (fp.started_at_ms - start_at_ms).abs() <= 2_000
            && (fp.duration_sec - duration_sec).abs() <= 1.5
            && fp.chars == chars
    }) {
        list.swap_remove(pos);
        return true;
    }
    if is_hoshi_import && duration_sec > 0.0 {
        let ev_end_ms = start_at_ms.saturating_add((duration_sec * 1000.0).round() as i64);
        if let Some(fp) = list.iter_mut().find(|fp| {
            start_at_ms >= fp.started_at_ms - 2_000
                && ev_end_ms <= fp.ended_at_ms + 2_000
                && fp.remaining_hoshi_sec + 2.0 >= duration_sec
                && (chars == 0 || fp.remaining_hoshi_chars + 10 >= chars)
        }) {
            fp.remaining_hoshi_sec = (fp.remaining_hoshi_sec - duration_sec).max(0.0);
            fp.remaining_hoshi_chars = (fp.remaining_hoshi_chars - chars).max(0);
            return true;
        }
    }
    false
}

#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub fn build_learning_report(
    app: AppHandle,
    language: Option<String>,
    day_start_hour: Option<i32>,
    reset_minutes: Option<i32>,
    include_anki: Option<bool>,
    include_fushi: Option<bool>,
    anki_db_path: Option<String>,
    fushi_db_path: Option<String>,
) -> Result<LearningReport, String> {
    let lang_filter = match language.as_deref() {
        Some("ja") => "ja",
        Some("en") => "en",
        _ => "all",
    };
    let reset_min = reset_minutes
        .unwrap_or_else(|| day_start_hour.unwrap_or(5) * 60)
        .clamp(0, 1439);
    let reset_min_i64 = i64::from(reset_min);
    let use_anki = include_anki.unwrap_or(true);
    let use_fushi = include_fushi.unwrap_or(true);

    let mut daily: BTreeMap<NaiveDate, DailyBucket> = BTreeMap::new();
    // Key books by stable source identity so distinct editions/works never collide.
    // Unambiguous 1-to-1 Belldandy <-> Fushi pairs are merged cleanly after accumulation.
    let mut belldandy_books: HashMap<(String, String), BookAccum> = HashMap::new();
    let mut belldandy_sessions_pool: HashMap<(String, String), Vec<SessionFingerprint>> =
        HashMap::new();
    let mut fushi_books: HashMap<(String, String, bool), BookAccum> = HashMap::new();
    let mut mining_source_map: HashMap<(String, String), (i64, i64)> = HashMap::new();
    let mut sources = ReportSources::default();

    // 1. Belldandy Desktop Books (live + statistics archive)
    let mut belldandy_dirs: Vec<(PathBuf, library::BookMetadata)> = library::book_dirs(&app);
    if let Ok(entries) = fs::read_dir(statistics::archive_directory(&app)) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(meta) = library::load_metadata_at(&path) {
                belldandy_dirs.push((path, meta));
            }
        }
    }
    for (path, meta) in belldandy_dirs {
        let title = library::display_title(&meta);
        let book_lang = guess_book_language(&title, meta.book_language.as_deref());
        if !matches_lang_filter(book_lang, lang_filter) {
            continue;
        }
        let sessions = match statistics::load_readonly(&path) {
            Ok(Some(sessions)) => sessions,
            Ok(None) => continue,
            Err(error) => {
                eprintln!("Skipping unreadable statistics in report: {error}");
                continue;
            }
        };
        if sessions.is_empty() {
            continue;
        }
        let has_audio = path.join("sasayaki_match.json").is_file()
            || path.join("sasayaki_playback.json").is_file();
        let stable_key: String = meta.folder.nfc().collect();
        let title_key = normalized_book_merge_key(&title);
        let mut had_activity = false;
        for change in sessions.values() {
            let Some(session) = &change.value else {
                continue;
            };
            if session.reading_time <= 0.0 && session.characters_read <= 0 {
                continue;
            }
            had_activity = true;
            if session.started_at > 0 {
                let min_end = session
                    .started_at
                    .saturating_add((session.reading_time * 1000.0).round() as i64);
                let ended_at_ms = session.ended_at.max(min_end);
                belldandy_sessions_pool
                    .entry((title_key.clone(), book_lang.to_string()))
                    .or_default()
                    .push(SessionFingerprint {
                        started_at_ms: session.started_at,
                        ended_at_ms,
                        duration_sec: session.reading_time,
                        chars: session.characters_read,
                        remaining_hoshi_sec: session.reading_time,
                        remaining_hoshi_chars: session.characters_read,
                    });
            }
            let date = statistics::StatisticsDay::date(
                library::ms_to_apple(session.started_at),
                reset_min_i64,
            );
            let bucket = daily.entry(date).or_default();
            // Light novel reading and audiobook-assisted reading (听读) are unified in `reading_sec`.
            // `audiobook_sec` records the audio-linked book subset without deducting from reading.
            bucket.reading_sec += session.reading_time;
            if has_audio {
                bucket.audiobook_sec += session.reading_time;
            }
            if session.characters_read > 0 {
                bucket.chars += session.characters_read;
                if session.reading_time >= 10.0 {
                    bucket.speed_chars += session.characters_read;
                    bucket.speed_sec += session.reading_time;
                }
            }
            let entry_book = belldandy_books
                .entry((stable_key.clone(), book_lang.to_string()))
                .or_insert_with(|| BookAccum {
                    title: title.clone(),
                    ..Default::default()
                });
            entry_book.sec += session.reading_time;
            entry_book.chars += session.characters_read;
            if session.characters_read > 0 && session.reading_time >= 10.0 {
                entry_book.speed_sec += session.reading_time;
                entry_book.speed_chars += session.characters_read;
            }
            entry_book.from_belldandy = true;
            entry_book.has_audio |= has_audio;
        }
        if had_activity {
            sources.belldandy_books += 1;
        }
    }

    // 2. Fushi historical & live data (cached in memory, SQLite Online Backup snapshot)
    let resolved_fushi = fushi_db_path
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(detect_fushi_db);
    sources.fushi_db_path = resolved_fushi
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    if use_fushi
        && let Some(ref fpath) = resolved_fushi
        && let Some(snap) = load_fushi_snapshot_cached(fpath)
    {
        sources.fushi_connected = true;
        sources.fushi_deduped_rows = snap.deduped_rows;
        for ev in &snap.events {
            if !matches_lang_filter(ev.language, lang_filter) {
                continue;
            }
            let date = if ev.start_at_ms > 0 {
                ms_to_shifted_date_minutes(ev.start_at_ms, reset_min_i64)
            } else {
                ev.fallback_date
            };
            let Some(date) = date else {
                continue;
            };
            match ev.media_kind {
                "book" | "audiobook" => {
                    let title_key = normalized_book_merge_key(&ev.title);
                    if consume_cross_source_duplicate(
                        &mut belldandy_sessions_pool,
                        &title_key,
                        ev.language,
                        ev.start_at_ms,
                        ev.duration_sec,
                        ev.chars,
                        ev.is_hoshi_import,
                    ) {
                        sources.fushi_deduped_rows += 1;
                        continue;
                    }
                    let bucket = daily.entry(date).or_default();
                    let is_audio = ev.media_kind == "audiobook";
                    bucket.reading_sec += ev.duration_sec;
                    if is_audio {
                        bucket.audiobook_sec += ev.duration_sec;
                    }
                    if ev.chars > 0 {
                        bucket.chars += ev.chars;
                        if ev.duration_sec >= 10.0 {
                            bucket.speed_chars += ev.chars;
                            bucket.speed_sec += ev.duration_sec;
                        }
                    }
                    let entry = fushi_books
                        .entry((ev.media_key.clone(), ev.language.to_string(), false))
                        .or_insert_with(|| BookAccum {
                            title: ev.title.clone(),
                            ..Default::default()
                        });
                    if !ev.title.trim().is_empty() {
                        entry.title = ev.title.clone();
                    }
                    entry.sec += ev.duration_sec;
                    entry.chars += ev.chars;
                    if ev.chars > 0 && ev.duration_sec >= 10.0 {
                        entry.speed_sec += ev.duration_sec;
                        entry.speed_chars += ev.chars;
                    }
                    entry.from_fushi = true;
                    entry.has_audio |= is_audio;
                }
                "video" => {
                    let bucket = daily.entry(date).or_default();
                    bucket.video_sec += ev.duration_sec;
                }
                "game" => {
                    let bucket = daily.entry(date).or_default();
                    bucket.game_sec += ev.duration_sec;
                    if ev.chars > 0 {
                        bucket.chars += ev.chars;
                    }
                    let entry = fushi_books
                        .entry((ev.media_key.clone(), ev.language.to_string(), true))
                        .or_insert_with(|| BookAccum {
                            title: ev.title.clone(),
                            is_game: true,
                            ..Default::default()
                        });
                    if !ev.title.trim().is_empty() {
                        entry.title = ev.title.clone();
                    }
                    entry.sec += ev.duration_sec;
                    entry.chars += ev.chars;
                    entry.from_fushi = true;
                }
                _ => {}
            }
        }
    }

    // Merge Belldandy + Fushi top_books ONLY on unambiguous 1-to-1 (normalized_title, lang)
    // book matches; keep distinct Fushi media_keys or ambiguous titles cleanly separate.
    let mut belldandy_title_counts: HashMap<(String, String), usize> = HashMap::new();
    for ((_, lang), acc) in &belldandy_books {
        *belldandy_title_counts
            .entry((normalized_book_merge_key(&acc.title), lang.clone()))
            .or_insert(0) += 1;
    }
    let mut fushi_title_counts: HashMap<(String, String), usize> = HashMap::new();
    for ((_, lang, is_game), acc) in &fushi_books {
        if !is_game {
            *fushi_title_counts
                .entry((normalized_book_merge_key(&acc.title), lang.clone()))
                .or_insert(0) += 1;
        }
    }
    let mut book_totals: HashMap<(String, String, bool), BookAccum> = HashMap::new();
    for ((stable_key, lang), acc) in belldandy_books {
        let tkey = normalized_book_merge_key(&acc.title);
        let unique_cross = belldandy_title_counts.get(&(tkey.clone(), lang.clone())) == Some(&1)
            && fushi_title_counts.get(&(tkey.clone(), lang.clone())) == Some(&1);
        let out_key = if unique_cross {
            (format!("merged:{tkey}"), lang, false)
        } else {
            (format!("belldandy:{stable_key}"), lang, false)
        };
        book_totals.insert(out_key, acc);
    }
    for ((media_key, lang, is_game), acc) in fushi_books {
        let tkey = normalized_book_merge_key(&acc.title);
        let unique_cross = !is_game
            && belldandy_title_counts.get(&(tkey.clone(), lang.clone())) == Some(&1)
            && fushi_title_counts.get(&(tkey.clone(), lang.clone())) == Some(&1);
        let out_key = if unique_cross {
            (format!("merged:{tkey}"), lang, false)
        } else {
            (format!("fushi:{media_key}"), lang, is_game)
        };
        book_totals
            .entry(out_key)
            .and_modify(|existing| {
                existing.sec += acc.sec;
                existing.chars += acc.chars;
                existing.speed_sec += acc.speed_sec;
                existing.speed_chars += acc.speed_chars;
                existing.from_fushi |= acc.from_fushi;
                existing.has_audio |= acc.has_audio;
            })
            .or_insert(acc);
    }

    // 3. Anki collection.anki2 (cached in memory, SQLite Online Backup snapshot)
    let resolved_anki = anki_db_path
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(detect_anki_db);
    sources.anki_db_path = resolved_anki
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    let mut total_mined = 0i64;
    let mut studied_mined = 0i64;

    if use_anki
        && let Some(ref apath) = resolved_anki
        && let Some(snap) = load_anki_snapshot_cached(apath)
    {
        sources.anki_connected = true;
        for rev in &snap.revs {
            if !matches_lang_filter(rev.lang, lang_filter) {
                continue;
            }
            let Some(date) = ms_to_shifted_date_minutes(rev.rev_ms, reset_min_i64) else {
                continue;
            };
            daily.entry(date).or_default().anki_sec += rev.sec;
        }
        for note in &snap.mined {
            if !matches_lang_filter(note.lang, lang_filter) {
                continue;
            }
            let Some(date) = ms_to_shifted_date_minutes(note.nid_ms, reset_min_i64) else {
                continue;
            };
            let bucket = daily.entry(date).or_default();
            if note.lang == "ja" {
                bucket.mined_ja += 1;
            } else {
                bucket.mined_en += 1;
            }
            total_mined += 1;
            if note.studied {
                studied_mined += 1;
            }
            let stat = mining_source_map
                .entry((note.source.clone(), note.lang.to_string()))
                .or_default();
            stat.0 += 1;
            if note.studied {
                stat.1 += 1;
            }
        }
    }

    Ok(assemble_report(
        lang_filter,
        reset_min,
        today_shifted_minutes(reset_min_i64),
        sources,
        &daily,
        &book_totals,
        &mining_source_map,
        total_mined,
        studied_mined,
    ))
}

#[allow(clippy::too_many_arguments)]
fn assemble_report(
    lang_filter: &str,
    reset_minutes: i32,
    today: NaiveDate,
    sources: ReportSources,
    daily: &BTreeMap<NaiveDate, DailyBucket>,
    book_totals: &HashMap<(String, String, bool), BookAccum>,
    mining_source_map: &HashMap<(String, String), (i64, i64)>,
    total_mined: i64,
    studied_mined: i64,
) -> LearningReport {
    let mut weekly_time = Vec::new();
    let mut cumulative_time = Vec::new();
    let mut weekly_mining = Vec::new();
    let mut reading_speed = Vec::new();

    let (start_date, end_date, total_days) = match (daily.keys().next(), daily.keys().next_back()) {
        (Some(&start), Some(&end)) => {
            let days = (end - start).num_days().max(0) as usize + 1;
            (Some(start), Some(end), days)
        }
        _ => (None, None, 0),
    };

    let mut anki_sec = 0.0;
    let mut reading_sec = 0.0;
    let mut audiobook_sec = 0.0;
    let mut video_sec = 0.0;
    let mut game_sec = 0.0;
    let mut total_chars = 0i64;
    let mut total_speed_chars = 0i64;
    let mut total_speed_sec = 0.0;
    let mut active_mining_days = 0usize;

    for b in daily.values() {
        anki_sec += b.anki_sec;
        reading_sec += b.reading_sec;
        audiobook_sec += b.audiobook_sec.min(b.reading_sec);
        video_sec += b.video_sec;
        game_sec += b.game_sec;
        total_chars += b.chars;
        total_speed_chars += b.speed_chars;
        total_speed_sec += b.speed_sec;
        if b.mined_ja + b.mined_en > 0 {
            active_mining_days += 1;
        }
    }

    let mut recent4w_sec = 0.0;
    let mut recent4w_mined = 0i64;
    let mut recent4w_days = 0usize;
    if let (Some(start), Some(end)) = (start_date, end_date) {
        // Anchor "last 4 weeks" to today (or end if data is ahead of system clock) so idle weeks are reflected honestly.
        let window_end = today.max(end);
        let cutoff = (window_end - Duration::days(27)).max(start);
        recent4w_days = (window_end - cutoff).num_days().max(0) as usize + 1;
        for (_, b) in daily.range(cutoff..=window_end) {
            recent4w_sec += b.anki_sec + b.reading_sec + b.video_sec + b.game_sec;
            recent4w_mined += b.mined_ja + b.mined_en;
        }

        let mut wk = week_monday(start);
        let mut cum_anki = 0.0;
        let mut cum_read = 0.0;
        let mut cum_audio = 0.0;
        let mut cum_video = 0.0;
        let mut cum_game = 0.0;

        while wk <= end {
            let wk_start = wk.max(start);
            let wk_end = (wk + Duration::days(6)).min(end);
            let span_days = (wk_end - wk_start).num_days().max(0) as usize + 1;
            let mut w_anki = 0.0;
            let mut w_read = 0.0;
            let mut w_audio = 0.0;
            let mut w_video = 0.0;
            let mut w_game = 0.0;
            let mut w_chars = 0i64;
            let mut w_speed_sec = 0.0;
            let mut w_ja = 0i64;
            let mut w_en = 0i64;

            for (_, b) in daily.range(wk_start..=wk_end) {
                w_anki += b.anki_sec;
                w_read += b.reading_sec;
                w_audio += b.audiobook_sec.min(b.reading_sec);
                w_video += b.video_sec;
                w_game += b.game_sec;
                w_chars += b.speed_chars;
                w_speed_sec += b.speed_sec;
                w_ja += b.mined_ja;
                w_en += b.mined_en;
            }

            let d_f = span_days as f64;
            let m_anki = w_anki / 60.0 / d_f;
            let m_read = w_read / 60.0 / d_f;
            let m_audio = (w_audio / 60.0 / d_f).min(m_read);
            let m_video = w_video / 60.0 / d_f;
            let m_game = w_game / 60.0 / d_f;
            let m_total = m_anki + m_read + m_video + m_game;

            let r_read = round1(m_read);
            weekly_time.push(WeeklyTimePoint {
                week_start: wk_start.format("%Y-%m-%d").to_string(),
                days: span_days,
                anki: round1(m_anki),
                reading: r_read,
                audiobook: round1(m_audio).min(r_read),
                video: round1(m_video),
                game: round1(m_game),
                total: round1(m_total),
            });

            cum_anki += w_anki / 3600.0;
            cum_read += w_read / 3600.0;
            cum_audio += w_audio / 3600.0;
            cum_video += w_video / 3600.0;
            cum_game += w_game / 3600.0;
            let c_read = round2(cum_read);
            cumulative_time.push(CumulativeTimePoint {
                date: wk_end.format("%Y-%m-%d").to_string(),
                anki: round2(cum_anki),
                reading: c_read,
                audiobook: round2(cum_audio).min(c_read),
                video: round2(cum_video),
                game: round2(cum_game),
                total: round2(cum_anki + cum_read + cum_video + cum_game),
            });

            weekly_mining.push(WeeklyMiningPoint {
                week_start: wk_start.format("%Y-%m-%d").to_string(),
                days: span_days,
                ja: round1(w_ja as f64 / d_f),
                en: round1(w_en as f64 / d_f),
                total: round1((w_ja + w_en) as f64 / d_f),
            });

            if w_chars > 0 && w_speed_sec >= 300.0 {
                let hrs = w_speed_sec / 3600.0;
                reading_speed.push(ReadingSpeedPoint {
                    week_start: wk_start.format("%Y-%m-%d").to_string(),
                    chars: w_chars,
                    hours: round2(hrs),
                    speed_cph: (w_chars as f64 / hrs).round(),
                });
            }

            wk += Duration::days(7);
        }
    }

    let total_sec = anki_sec + reading_sec + video_sec + game_sec;
    // Prefer complete 7-day weeks for Peak Week so a single-day partial first/last week
    // does not distort the peak; fall back to all weeks if no full week exists yet.
    let has_full_week = weekly_time.iter().any(|p| p.days >= 7);
    let peak_week_avg_min = weekly_time
        .iter()
        .filter(|p| !has_full_week || p.days >= 7)
        .map(|p| p.total)
        .fold(0.0_f64, f64::max);

    let mut mining_sources: Vec<MiningSourceStat> = mining_source_map
        .iter()
        .map(|((name, lang), &(mined, studied))| MiningSourceStat {
            name: name.clone(),
            language: lang.clone(),
            mined,
            studied,
            studied_pct: if mined > 0 {
                round1(studied as f64 * 100.0 / mined as f64)
            } else {
                0.0
            },
        })
        .collect();
    mining_sources.sort_by(|a, b| b.mined.cmp(&a.mined).then_with(|| a.name.cmp(&b.name)));
    mining_sources.truncate(25);

    let mut top_books: Vec<BookReportItem> = book_totals
        .iter()
        .filter(|(_, acc)| acc.sec >= 60.0 || acc.chars >= 500)
        .map(|((_, lang, _), acc)| {
            let hours = acc.sec / 3600.0;
            // Keep per-book speed aligned with the trend reading speed rule (valid book sessions >= 10s).
            let speed_cph = if !acc.is_game && acc.speed_sec >= 60.0 && acc.speed_chars > 0 {
                (acc.speed_chars as f64 / (acc.speed_sec / 3600.0)).round()
            } else {
                0.0
            };
            let origin = match (acc.from_belldandy, acc.from_fushi) {
                (true, true) => "Belldandy + Fushi",
                (true, false) => "Belldandy",
                (false, true) => "Fushi",
                (false, false) => "Belldandy",
            };
            let media_kind = if acc.is_game {
                "game"
            } else if acc.has_audio {
                "audiobook"
            } else {
                "book"
            };
            BookReportItem {
                title: acc.title.clone(),
                language: lang.clone(),
                hours: round2(hours),
                chars: acc.chars,
                speed_cph,
                origin: origin.to_string(),
                media_kind: media_kind.to_string(),
            }
        })
        .collect();
    top_books.sort_by(|a, b| b.hours.total_cmp(&a.hours));
    top_books.truncate(25);

    let summary = ReportSummary {
        start_date: start_date
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_default(),
        end_date: end_date
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_default(),
        total_days,
        total_hours: round1(total_sec / 3600.0),
        daily_avg_min: if total_days > 0 {
            round1(total_sec / 60.0 / total_days as f64)
        } else {
            0.0
        },
        recent4w_avg_min: if recent4w_days > 0 {
            round1(recent4w_sec / 60.0 / recent4w_days as f64)
        } else {
            0.0
        },
        peak_week_avg_min: round1(peak_week_avg_min),
        anki_hours: round1(anki_sec / 3600.0),
        reading_hours: round1(reading_sec / 3600.0),
        audiobook_hours: round1(audiobook_sec / 3600.0),
        video_hours: round1(video_sec / 3600.0),
        game_hours: round1(game_sec / 3600.0),
        total_chars,
        avg_speed_cph: if total_speed_sec > 60.0 {
            (total_speed_chars as f64 / (total_speed_sec / 3600.0)).round()
        } else {
            0.0
        },
        total_mined,
        studied_mined,
        daily_avg_mined: if total_days > 0 {
            round1(total_mined as f64 / total_days as f64)
        } else {
            0.0
        },
        recent4w_avg_mined: if recent4w_days > 0 {
            round1(recent4w_mined as f64 / recent4w_days as f64)
        } else {
            0.0
        },
        active_mining_days,
    };

    LearningReport {
        language: lang_filter.to_string(),
        day_start_hour: reset_minutes / 60,
        reset_minutes,
        sources,
        summary,
        weekly_time,
        cumulative_time,
        weekly_mining,
        reading_speed,
        mining_sources,
        top_books,
    }
}

#[tauri::command]
pub fn export_learning_report_html(
    report: LearningReport,
    output_path: String,
    open_after: Option<bool>,
) -> Result<ExportReportResult, String> {
    let mut sanitized = report.clone();
    sanitized.sources.anki_db_path = None;
    sanitized.sources.fushi_db_path = None;
    let json_data = serde_json::to_string(&sanitized)
        .map_err(|e| e.to_string())?
        .replace("</", "<\\/");
    let title_lang = match report.language.as_str() {
        "ja" => "日语",
        "en" => "英语",
        _ => "双语（日/英）",
    };
    let reset_label = format_reset_time(report.reset_minutes);
    let last_week_note = report
        .weekly_time
        .last()
        .filter(|w| w.days < 7)
        .map(|w| format!("（末周 {} 天）", w.days))
        .unwrap_or_default();
    let html = format!(
        r##"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>Belldandy {title_lang}学习时间与挖矿趋势报告 ({start} — {end})</title>
<style>
  :root {{ --bg:#ffffff; --fg:#111827; --muted:#6b7280; --border:#e5e7eb; --card:#f9fafb; }}
  * {{ box-sizing:border-box; }}
  body {{ margin:0; padding:32px 24px 64px; background:var(--bg); color:var(--fg); font-family:"Segoe UI Variable Text","PingFang SC","Noto Sans SC","Microsoft YaHei UI",sans-serif; line-height:1.6; }}
  .wrap {{ max-width:980px; margin:0 auto; }}
  h1 {{ font-size:24px; margin:0 0 6px; font-weight:700; }}
  h2 {{ font-size:17px; margin:32px 0 10px; font-weight:700; }}
  .meta {{ color:var(--muted); font-size:13px; margin:0 0 8px; }}
  .kpis {{ display:flex; flex-wrap:wrap; gap:14px 18px; margin:12px 0 16px; font-size:14px; font-weight:600; }}
  .kpis span b {{ color:#111827; }}
  .legend {{ display:flex; flex-wrap:wrap; gap:10px 14px; align-items:center; font-size:13px; margin:10px 0 14px; color:#374151; }}
  .legend button {{ display:inline-flex; align-items:center; gap:5px; padding:3px 6px; border:1px solid transparent; border-radius:6px; background:transparent; color:inherit; font:inherit; cursor:pointer; }}
  .legend button:hover {{ background:#f3f4f6; }}
  .legend button[aria-pressed="false"] {{ opacity:.45; text-decoration:line-through; }}
  .legend i {{ display:inline-block; width:11px; height:11px; border-radius:2px; }}
  .split-toggle {{ margin-left:auto; display:inline-flex; align-items:center; gap:6px; font-size:12px; color:var(--muted); cursor:pointer; }}
  .chart-box {{ position:relative; border:1px solid var(--border); border-radius:10px; padding:12px; background:#fff; }}
  svg {{ width:100%; height:auto; display:block; overflow:visible; }}
  .tooltip {{ position:fixed; pointer-events:none; background:rgba(17,24,39,.94); color:#fff; padding:8px 10px; border-radius:8px; font-size:12px; line-height:1.5; z-index:99; display:none; box-shadow:0 8px 24px rgba(0,0,0,.22); }}
  table {{ width:100%; border-collapse:collapse; font-size:13px; margin-top:10px; }}
  th, td {{ padding:8px 10px; border-bottom:1px solid var(--border); text-align:left; }}
  th {{ color:var(--muted); font-weight:600; font-size:12px; }}
  .bar-track {{ height:10px; background:#e5e7eb; border-radius:999px; overflow:hidden; min-width:120px; }}
  .bar-studied {{ height:100%; background:#111827; }}
  .num {{ text-align:right; font-variant-numeric:tabular-nums; }}
</style>
</head>
<body>
<div class="wrap">
  <h1>Belldandy {title_lang}学习时间趋势</h1>
  <p class="meta">{start} — {end} · 共 {days} 天 · 日切点 {reset_label} · 每周日均分钟{last_week_note}与累计学习小时</p>
  <p class="meta">读轻小说与有声书听读默认合并计入阅读（不重复累计），可点击图例开关类别或勾选按绑定音频书籍拆看。</p>
  <div class="kpis" id="time-kpis"></div>
  <div class="legend" id="time-legend"></div>
  <h2>每周日均时间</h2>
  <div class="chart-box"><svg id="weekly-time-svg" viewBox="0 0 920 290"></svg></div>
  <h2>累计学习时间</h2>
  <div class="chart-box"><svg id="cum-time-svg" viewBox="0 0 920 260"></svg></div>
  <h2>阅读速度趋势（字/小时）</h2>
  <div class="chart-box"><svg id="speed-svg" viewBox="0 0 920 220"></svg></div>
  <h2>每周日均单词挖掘趋势</h2>
  <div class="kpis" id="mine-kpis"></div>
  <div class="chart-box"><svg id="mining-svg" viewBox="0 0 920 230"></svg></div>
  <h2>挖矿词源与学习完成度（Studied / Mined）</h2>
  <table><thead><tr><th>来源作品</th><th>语种</th><th>已学 / 已挖</th><th>进度</th><th class="num">完成率</th></tr></thead><tbody id="sources-tbody"></tbody></table>
  <h2>书籍与作品明细（Top 25）</h2>
  <table><thead><tr><th>作品</th><th>来源</th><th class="num">累计时长</th><th class="num">累计字数</th><th class="num">均速 (字/时)</th></tr></thead><tbody id="books-tbody"></tbody></table>
</div>
<div class="tooltip" id="tip"></div>
<script>
const R = {json_data};
const tip = document.getElementById('tip');
const showTip = (e, html) => {{
  tip.innerHTML = html;
  tip.style.display = 'block';
  const rect = tip.getBoundingClientRect();
  const x = Math.max(10, Math.min(window.innerWidth - rect.width - 12, e.clientX + 14));
  const y = Math.max(10, Math.min(window.innerHeight - rect.height - 12, e.clientY - 24));
  tip.style.left = x + 'px';
  tip.style.top = y + 'px';
}};
const hideTip = () => {{ tip.style.display = 'none'; }};
const S = R.summary;
const readingLabel = R.language === 'en' ? '英文阅读（含听读）' : '读轻小说（含听读）';
document.getElementById('time-kpis').innerHTML = `
  <span>全期日均 <b>${{S.dailyAvgMin}} 分钟</b></span>
  <span>最近 4 周 <b>${{S.recent4wAvgMin}} 分钟/天</b></span>
  <span>峰值周 <b>${{S.peakWeekAvgMin}} 分钟/天</b></span>
  <span>总累计 <b>${{S.totalHours}} 小时</b></span>
  <span>背单词 <b>${{S.ankiHours}} h</b></span>
  <span>${{readingLabel}} <b>${{S.readingHours}} h</b>${{S.audiobookHours > 0 ? ` <small style="color:#6b7280;font-weight:400">(其中绑定音频书籍 ${{S.audiobookHours}} h)</small>` : ''}}</span>
  ${{S.videoHours > 0 ? `<span>看番 <b>${{S.videoHours}} h</b></span>` : ''}}
  ${{S.gameHours > 0 ? `<span>Galgame <b>${{S.gameHours}} h</b></span>` : ''}}
`;
let splitAudiobook = false;
const activeKeys = new Set(['anki', 'video', 'reading', 'readingOnly', 'audiobook', 'game']);
function getSeriesDefs() {{
  if (splitAudiobook) {{
    return [
      {{ key:'anki', label:'背单词', color:'#4da3ff' }},
      {{ key:'video', label:'看番', color:'#f59e56' }},
      {{ key:'readingOnly', label: R.language === 'en' ? '无音频英文书' : '无音频轻小说', color:'#76d18a' }},
      {{ key:'audiobook', label: R.language === 'en' ? '绑定音频英文书' : '绑定音频轻小说', color:'#b088f9' }},
      {{ key:'game', label:'Galgame', color:'#f472b6' }},
    ];
  }}
  return [
    {{ key:'anki', label:'背单词', color:'#4da3ff' }},
    {{ key:'video', label:'看番', color:'#f59e56' }},
    {{ key:'reading', label: readingLabel, color:'#76d18a' }},
    {{ key:'game', label:'Galgame', color:'#f472b6' }},
  ];
}}
function enrichRows(rows, decimals) {{
  const factor = Math.pow(10, decimals);
  const r = v => Math.round(v * factor) / factor;
  return rows.map(row => {{
    const readingOnly = r(Math.max(0, (row.reading || 0) - (row.audiobook || 0)));
    return {{ ...row, readingOnly }};
  }});
}}
document.getElementById('mine-kpis').innerHTML = `
  <span>累计挖掘 <b>${{S.totalMined.toLocaleString()}} 条</b></span>
  <span>已学 <b>${{S.studiedMined.toLocaleString()}} 条</b></span>
  <span>全期日均 <b>${{S.dailyAvgMined}} 条</b></span>
  <span>最近 4 周 <b>${{S.recent4wAvgMined}} 条/天</b></span>
`;
function smoothPath(pts) {{
  if (pts.length < 2) return '';
  let d = `M${{pts[0][0].toFixed(1)}},${{pts[0][1].toFixed(1)}}`;
  for (let i = 0; i < pts.length - 1; i++) {{
    const [x0, y0] = pts[i], [x1, y1] = pts[i + 1];
    const cx = (x0 + x1) / 2;
    d += ` C${{cx.toFixed(1)}},${{y0.toFixed(1)}} ${{cx.toFixed(1)}},${{y1.toFixed(1)}} ${{x1.toFixed(1)}},${{y1.toFixed(1)}}`;
  }}
  return d;
}}
function renderStacked(svgId, rawRows, keys, unit, xKey, decimals) {{
  const svg = document.getElementById(svgId);
  if (!rawRows.length) {{ svg.innerHTML = '<text x="460" y="130" text-anchor="middle" fill="#9ca3af" font-size="13">暂无数据</text>'; return; }}
  const factor = Math.pow(10, decimals);
  const rNum = v => Math.round(v * factor) / factor;
  const rows = rawRows.map(row => {{
    const total = rNum(keys.reduce((acc, k) => acc + (row[k.key] || 0), 0));
    return {{ ...row, _total: total }};
  }});
  const W=920, H=svg.viewBox.baseVal.height, ml=52, mr=22, mt=16, mb=34;
  const cw=W-ml-mr, ch=H-mt-mb;
  const maxY = Math.max(1, ...rows.map(r => r._total)) * 1.12;
  const xAt = i => rows.length === 1 ? ml + cw/2 : ml + (i / (rows.length - 1)) * cw;
  const yAt = v => mt + ch - (v / maxY) * ch;
  let out = '';
  for (let t = 0; t <= 4; t++) {{
    const val = (maxY * t) / 4;
    const y = yAt(val);
    out += `<line x1="${{ml}}" y1="${{y.toFixed(1)}}" x2="${{W-mr}}" y2="${{y.toFixed(1)}}" stroke="#e5e7eb" stroke-width="1"/>`;
    out += `<text x="${{ml-8}}" y="${{(y+4).toFixed(1)}}" text-anchor="end" fill="#6b7280" font-size="11">${{Math.round(val)}}</text>`;
  }}
  let prevTop = rows.map(() => 0);
  if (rows.length === 1) {{
    const x = xAt(0);
    for (const s of keys) {{
      const v = rows[0][s.key] || 0;
      if (v > 0) {{
        const yTop = yAt(prevTop[0] + v), yBot = yAt(prevTop[0]);
        out += `<rect x="${{(x - 24).toFixed(1)}}" y="${{yTop.toFixed(1)}}" width="48" height="${{Math.max(1, yBot - yTop).toFixed(1)}}" fill="${{s.color}}" fill-opacity="0.78" rx="3"/>`;
      }}
      prevTop[0] += v;
    }}
  }} else {{
    for (const s of keys) {{
      const top = rows.map((r, i) => prevTop[i] + (r[s.key] || 0));
      const hasAny = top.some((v, i) => v > prevTop[i]);
      if (hasAny) {{
        const upper = top.map((v, i) => [xAt(i), yAt(v)]);
        const lower = prevTop.map((v, i) => [xAt(i), yAt(v)]).reverse();
        const d = smoothPath(upper) + ` L${{lower[0][0].toFixed(1)}},${{lower[0][1].toFixed(1)}} ` + smoothPath(lower).replace(/^M[^ ]+/, '') + ' Z';
        out += `<path d="${{d}}" fill="${{s.color}}" fill-opacity="0.72"/>`;
      }}
      prevTop = top;
    }}
    const totalPts = rows.map((r, i) => [xAt(i), yAt(r._total)]);
    out += `<path d="${{smoothPath(totalPts)}}" fill="none" stroke="#111827" stroke-width="1.8"/>`;
  }}
  const step = Math.max(1, Math.ceil(rows.length / 8));
  rows.forEach((r, i) => {{
    if (i % step === 0 || i === rows.length - 1) {{
      out += `<text x="${{xAt(i).toFixed(1)}}" y="${{H-10}}" text-anchor="middle" fill="#6b7280" font-size="11">${{r[xKey].slice(0,7)}}</text>`;
    }}
  }});
  rows.forEach((r, i) => {{
    const x = xAt(i);
    const w = Math.max(6, cw / Math.max(rows.length, 1));
    out += `<rect data-i="${{i}}" x="${{(x - w/2).toFixed(1)}}" y="${{mt}}" width="${{w.toFixed(1)}}" height="${{ch}}" fill="transparent"/>`;
  }});
  svg.innerHTML = out;
  svg.querySelectorAll('rect[data-i]').forEach(rect => {{
    rect.addEventListener('mousemove', e => {{
      const r = rows[Number(rect.dataset.i)];
      const daysTag = r.days && r.days < 7 ? `（${{r.days}} 天）` : '';
      const lines = keys.filter(k => r[k.key] > 0).map(k => `${{k.label}}: <b>${{r[k.key]}} ${{unit}}</b>`).join('<br>');
      showTip(e, `<b>${{r[xKey]}}${{daysTag}}</b><br>${{lines}}<br>总计: <b>${{r._total}} ${{unit}}</b>`);
    }});
    rect.addEventListener('mouseleave', hideTip);
  }});
}}
function redrawTimeCharts() {{
  const allDefs = getSeriesDefs();
  const visibleDefs = allDefs.filter(s => activeKeys.has(s.key));
  const legendEl = document.getElementById('time-legend');
  legendEl.innerHTML = allDefs.map(s => `<button type="button" data-k="${{s.key}}" aria-pressed="${{activeKeys.has(s.key)}}"><i style="background:${{s.color}}"></i>${{s.label}}</button>`).join('')
    + '<span><i style="background:#111827;height:2px;vertical-align:3px"></i> 总计</span>'
    + (S.audiobookHours > 0 ? `<label class="split-toggle"><input type="checkbox" id="split-audio" ${{splitAudiobook ? 'checked' : ''}}>按音频书籍拆看</label>` : '');
  legendEl.querySelectorAll('button[data-k]').forEach(btn => {{
    btn.addEventListener('click', () => {{
      const k = btn.dataset.k;
      if (activeKeys.has(k) && visibleDefs.length <= 1) return;
      if (activeKeys.has(k)) activeKeys.delete(k); else activeKeys.add(k);
      redrawTimeCharts();
    }});
  }});
  const chk = document.getElementById('split-audio');
  if (chk) chk.addEventListener('change', () => {{ splitAudiobook = chk.checked; redrawTimeCharts(); }});
  renderStacked('weekly-time-svg', enrichRows(R.weeklyTime, 1), visibleDefs, '分钟/天', 'weekStart', 1);
  renderStacked('cum-time-svg', enrichRows(R.cumulativeTime, 2), visibleDefs, '小时', 'date', 2);
}}
redrawTimeCharts();
renderStacked('mining-svg', R.weeklyMining, [{{key:'ja',label:'日语 Lapis',color:'#4da3ff'}},{{key:'en',label:'英语 Mining',color:'#76d18a'}}], '条/天', 'weekStart', 1);
(function renderSpeed() {{
  const svg = document.getElementById('speed-svg');
  const rows = R.readingSpeed;
  if (!rows.length) {{ svg.innerHTML = '<text x="460" y="110" text-anchor="middle" fill="#9ca3af" font-size="13">暂无阅读速度数据</text>'; return; }}
  const W=920, H=220, ml=52, mr=22, mt=16, mb=34, cw=W-ml-mr, ch=H-mt-mb;
  const maxY = Math.max(1000, ...rows.map(r => r.speedCph)) * 1.15;
  const times = rows.map(r => Date.parse(r.weekStart));
  const minT = Math.min(...times), maxT = Math.max(...times);
  const xAt = i => (rows.length === 1 || maxT <= minT) ? ml + cw/2 : ml + ((times[i] - minT) / (maxT - minT)) * cw;
  const yAt = v => mt + ch - (v / maxY) * ch;
  let out = '';
  for (let t = 0; t <= 4; t++) {{
    const val = (maxY * t) / 4, y = yAt(val);
    out += `<line x1="${{ml}}" y1="${{y.toFixed(1)}}" x2="${{W-mr}}" y2="${{y.toFixed(1)}}" stroke="#e5e7eb"/>`;
    out += `<text x="${{ml-8}}" y="${{(y+4).toFixed(1)}}" text-anchor="end" fill="#6b7280" font-size="11">${{Math.round(val)}}</text>`;
  }}
  const pts = rows.map((r, i) => [xAt(i), yAt(r.speedCph)]);
  out += `<path d="${{smoothPath(pts)}}" fill="none" stroke="#10b981" stroke-width="2.2"/>`;
  pts.forEach(([x, y], i) => {{ out += `<circle data-i="${{i}}" cx="${{x.toFixed(1)}}" cy="${{y.toFixed(1)}}" r="3.5" fill="#10b981"/>`; }});
  const step = Math.max(1, Math.ceil(rows.length / 8));
  rows.forEach((r, i) => {{ if (i % step === 0 || i === rows.length - 1) out += `<text x="${{xAt(i).toFixed(1)}}" y="${{H-10}}" text-anchor="middle" fill="#6b7280" font-size="11">${{r.weekStart.slice(0,7)}}</text>`; }});
  svg.innerHTML = out;
  svg.querySelectorAll('circle[data-i]').forEach(c => {{
    c.addEventListener('mousemove', e => {{ const r = rows[Number(c.dataset.i)]; showTip(e, `<b>${{r.weekStart}}</b><br>速度: <b>${{r.speedCph.toLocaleString()}} 字/时</b><br>字数: ${{r.chars.toLocaleString()}} (${{r.hours}} h)`); }});
    c.addEventListener('mouseleave', hideTip);
  }});
}})();
const esc = s => String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;');
document.getElementById('sources-tbody').innerHTML = R.miningSources.map(s => `
  <tr><td>${{esc(s.name)}}</td><td>${{s.language === 'ja' ? '日语' : '英语'}}</td><td>${{s.studied}} / ${{s.mined}}</td><td><div class="bar-track"><div class="bar-studied" style="width:${{s.studiedPct}}%"></div></div></td><td class="num">${{s.studiedPct}}%</td></tr>
`).join('') || '<tr><td colspan="5" style="color:#9ca3af">暂无挖矿词源数据</td></tr>';
document.getElementById('books-tbody').innerHTML = R.topBooks.map(b => `
  <tr><td>${{esc(b.title)}}</td><td>${{esc(b.origin)}}</td><td class="num">${{b.hours}} h</td><td class="num">${{b.chars.toLocaleString()}}</td><td class="num">${{b.speedCph ? b.speedCph.toLocaleString() : '—'}}</td></tr>
`).join('') || '<tr><td colspan="5" style="color:#9ca3af">暂无书籍阅读数据</td></tr>';
</script>
</body>
</html>"##,
        start = report.summary.start_date,
        end = report.summary.end_date,
        days = report.summary.total_days,
    );
    let path = PathBuf::from(&output_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&path, html).map_err(|e| e.to_string())?;
    let opened = if open_after.unwrap_or(true) {
        open::that(&path).is_ok()
    } else {
        false
    };
    Ok(ExportReportResult {
        path: output_path,
        opened,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deck_classification_separates_language_and_non_language_decks() {
        assert_eq!(classify_deck_language("Lapis"), Some("ja"));
        assert_eq!(classify_deck_language("English Mining"), Some("en"));
        assert_eq!(classify_deck_language("Belldandy-OALD::01-Stage1"), Some("en"));
        assert_eq!(classify_deck_language("考公::政治理论"), None);
        assert_eq!(classify_deck_language("结构化::母题"), None);
        assert!(is_mining_deck("Lapis"));
        assert!(is_mining_deck("Lapis-EN"));
        assert!(is_mining_deck("English Mining"));
        assert!(!is_mining_deck("Belldandy-OALD::01"));
    }

    #[test]
    fn fushi_language_respects_explicit_profile_over_cjk_title() {
        let mut profile_langs = HashMap::new();
        profile_langs.insert(2, "eng".to_string());
        profile_langs.insert(4, "ja".to_string());
        let book_profiles = HashMap::new();
        assert_eq!(guess_book_language("Test", Some("eng")), "en");
        assert_eq!(guess_book_language("Test", Some("jpn")), "ja");
        assert_eq!(guess_book_language("中文", Some("zh-CN")), "other");
        // Chinese-titled item under English profile stays English!
        assert_eq!(
            classify_fushi_language("英文播客精选", "pod-1", "video", 2, &profile_langs, &book_profiles),
            "en"
        );
        // English book accidentally opened under JA profile still classified as EN
        assert_eq!(
            classify_fushi_language("1 - Harry Potter and the Philosopher's Stone", "hp1", "book", 4, &profile_langs, &book_profiles),
            "en"
        );
        // Anime release with ASCII filename under JA/legacy profile stays JA
        assert_eq!(
            classify_fushi_language("[VCB-Studio] 2.5-jigen no Ririsa [08][Ma10p_1080p]", "v1", "video", 1, &profile_langs, &book_profiles),
            "ja"
        );
    }

    #[test]
    fn cross_source_session_dedup_is_one_to_one() {
        let mut pool: HashMap<(String, String), Vec<SessionFingerprint>> = HashMap::new();
        pool.entry(("my novel".to_string(), "ja".to_string()))
            .or_default()
            .push(SessionFingerprint {
                started_at_ms: 1_765_000_000_000,
                ended_at_ms: 1_765_000_600_000,
                duration_sec: 600.0,
                chars: 3000,
                remaining_hoshi_sec: 600.0,
                remaining_hoshi_chars: 3000,
            });
        // First matching Fushi event consumes the duplicate
        assert!(consume_cross_source_duplicate(
            &mut pool,
            "my novel",
            "ja",
            1_765_000_001_000,
            600.5,
            3000,
            false,
        ));
        // Second identical event is NOT consumed (strict 1-to-1)
        assert!(!consume_cross_source_duplicate(
            &mut pool,
            "my novel",
            "ja",
            1_765_000_001_000,
            600.5,
            3000,
            false,
        ));
        assert_eq!(format_reset_time(930), "15:30");
        assert_eq!(format_reset_time(1439), "23:59");
    }

    #[test]
    fn snapshot_conn_bounds_wait_under_exclusive_lock() {
        let dir = std::env::temp_dir().join(format!("belldandy-sqllock-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let db = dir.join("locked.db");
        let writer = Connection::open(&db).unwrap();
        writer
            .execute_batch("CREATE TABLE t (x INT); INSERT INTO t VALUES (1);")
            .unwrap();
        writer.execute_batch("BEGIN EXCLUSIVE; INSERT INTO t VALUES (2);").unwrap();

        let started = std::time::Instant::now();
        let snap = SnapshotConn::open(&db);
        let elapsed = started.elapsed();
        assert!(snap.is_none(), "exclusively locked DB should return None without hanging");
        assert!(
            elapsed < StdDuration::from_secs(6),
            "SnapshotConn::open took too long under lock: {elapsed:?}"
        );

        writer.execute_batch("COMMIT;").unwrap();
        drop(writer);
        let snap = SnapshotConn::open(&db).expect("unlocked DB should open cleanly");
        let count: i64 = snap
            .conn()
            .query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 2);
        drop(snap);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn report_unifies_novel_and_audiobook_without_double_counting() {
        let mut daily = BTreeMap::new();
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap(); // Monday
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        daily.insert(
            d1,
            DailyBucket {
                anki_sec: 3600.0,
                reading_sec: 1800.0,
                audiobook_sec: 0.0,
                chars: 6000,
                speed_chars: 6000,
                speed_sec: 1800.0,
                mined_ja: 20,
                ..Default::default()
            },
        );
        daily.insert(
            d2,
            DailyBucket {
                anki_sec: 1800.0,
                // Audio-assisted reading counts toward unified `reading_sec` AND subset `audiobook_sec`
                reading_sec: 3600.0,
                audiobook_sec: 3600.0,
                mined_ja: 10,
                ..Default::default()
            },
        );
        let report = assemble_report(
            "ja",
            270, // 04:30
            d2,
            ReportSources {
                belldandy_books: 1,
                anki_db_path: Some(r"C:\secret\user\collection.anki2".into()),
                fushi_db_path: Some(r"D:\secret\fushi.db".into()),
                anki_connected: true,
                fushi_connected: true,
                fushi_deduped_rows: 0,
            },
            &daily,
            &HashMap::new(),
            &HashMap::new(),
            30,
            15,
        );
        assert_eq!(report.reset_minutes, 270);
        assert_eq!(report.summary.total_days, 2);
        assert_eq!(report.summary.anki_hours, 1.5);
        assert_eq!(report.summary.reading_hours, 1.5);
        assert_eq!(report.summary.audiobook_hours, 1.0);
        assert_eq!(report.summary.total_hours, 3.0);
        assert_eq!(report.summary.daily_avg_min, 90.0);
        assert_eq!(report.summary.avg_speed_cph, 12000.0);
        assert_eq!(report.weekly_time.len(), 1);
        assert_eq!(report.weekly_time[0].reading, 45.0);
        assert_eq!(report.weekly_time[0].audiobook, 30.0);
        assert_eq!(report.weekly_time[0].total, 90.0);
        assert_eq!(report.cumulative_time[0].total, 3.0);

        let out = std::env::temp_dir().join(format!(
            "belldandy-report-test-{}.html",
            uuid::Uuid::new_v4()
        ));
        let exported =
            export_learning_report_html(report, out.to_string_lossy().into_owned(), Some(false))
                .unwrap();
        assert!(!exported.opened);
        let html = fs::read_to_string(&out).unwrap();
        let _ = fs::remove_file(&out);
        assert!(!html.contains("collection.anki2"));
        assert!(!html.contains("fushi.db"));
        assert!(html.contains("Belldandy 日语学习时间趋势"));
        assert!(html.contains("04:30"));
        assert!(html.contains("末周 2 天"));
    }

    #[test]
    fn fushi_dedup_handles_untimestamped_and_renamed_legacy_rows_by_key() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE profiles(id INTEGER PRIMARY KEY);
             INSERT INTO profiles VALUES (4);
             CREATE TABLE language_profiles(language_tag TEXT, profile_id INTEGER);
             INSERT INTO language_profiles VALUES ('ja', 4);
             CREATE TABLE book_profiles(book_key TEXT, profile_id INTEGER);
             CREATE TABLE audiobooks(book_key TEXT);
             CREATE TABLE study_segment_tombstones(profile_id INTEGER, media_kind TEXT, media_key TEXT);
             CREATE TABLE galgames(id TEXT, name TEXT, custom_data_json TEXT, language TEXT);
             CREATE TABLE study_segments(media_kind TEXT, media_key TEXT, title TEXT, start_at INTEGER, date_key TEXT, duration_ms INTEGER, chars INTEGER, profile_id INTEGER);
             INSERT INTO study_segments VALUES
               ('book', 'bk1', 'New Title', 0, '2026-10-01', 600000, 1500, 4),
               ('book', 'bk1', 'Old Title', 0, '2026-10-01', 600000, 1500, 1),
               ('book', 'bk1', 'New Title', 1700000001000, '2026-10-02', 300000, 800, 4),
               ('book', 'bk1', 'Old Title', 1700000002000, '2026-10-02', 300000, 800, 1);",
        )
        .unwrap();
        let snap = parse_fushi_snapshot(&conn).unwrap();
        assert_eq!(snap.deduped_rows, 2);
        assert_eq!(snap.events.len(), 2);
    }

    #[test]
    fn fushi_hourly_split_hoshi_import_deduplicates_cleanly() {
        // Case 1: Continuous 10-minute Belldandy session (19:55–20:05) split evenly into two 5m slices.
        let t_1955: i64 = 1_700_000_100_000;
        let t_2000: i64 = t_1955 + 300_000;
        let mut pool: HashMap<(String, String), Vec<SessionFingerprint>> = HashMap::new();
        pool.insert(
            ("harry potter".to_string(), "en".to_string()),
            vec![SessionFingerprint {
                started_at_ms: t_1955,
                ended_at_ms: t_1955 + 600_000,
                duration_sec: 600.0,
                chars: 4000,
                remaining_hoshi_sec: 600.0,
                remaining_hoshi_chars: 4000,
            }],
        );
        assert!(consume_cross_source_duplicate(
            &mut pool,
            "harry potter",
            "en",
            t_1955,
            300.0,
            2000,
            true,
        ));
        assert!(consume_cross_source_duplicate(
            &mut pool,
            "harry potter",
            "en",
            t_2000,
            300.0,
            2000,
            true,
        ));
        // Exhausted session budget must NOT swallow a third unrelated slice.
        assert!(!consume_cross_source_duplicate(
            &mut pool,
            "harry potter",
            "en",
            t_2000 + 600_000,
            300.0,
            1800,
            true,
        ));

        // Case 2: Paused cross-hour session (19:55–20:15 wall clock, 10m active reading)
        // split by Fushi proportionally into 150s (19:55) + 450s (20:00).
        let mut paused_pool: HashMap<(String, String), Vec<SessionFingerprint>> = HashMap::new();
        paused_pool.insert(
            ("harry potter".to_string(), "en".to_string()),
            vec![SessionFingerprint {
                started_at_ms: t_1955,
                ended_at_ms: t_1955 + 1_200_000, // 20:15 wall clock
                duration_sec: 600.0,
                chars: 4000,
                remaining_hoshi_sec: 600.0,
                remaining_hoshi_chars: 4000,
            }],
        );
        assert!(consume_cross_source_duplicate(
            &mut paused_pool,
            "harry potter",
            "en",
            t_1955,
            150.0,
            1000,
            true,
        ));
        assert!(consume_cross_source_duplicate(
            &mut paused_pool,
            "harry potter",
            "en",
            t_2000,
            450.0,
            3000,
            true,
        ));
        // Any extra slice exceeding remaining chars/duration is NOT swallowed.
        assert!(!consume_cross_source_duplicate(
            &mut paused_pool,
            "harry potter",
            "en",
            t_2000,
            60.0,
            400,
            true,
        ));
    }

    #[test]
    #[ignore = "reads real local Anki & Fushi databases on developer machine"]
    fn live_local_databases_report_smoke() {
        let t0 = std::time::Instant::now();
        let fushi_path = detect_fushi_db().expect("local fushi.db");
        let anki_path = detect_anki_db().expect("local collection.anki2");
        let fushi_snap = load_fushi_snapshot_cached(&fushi_path).expect("fushi snapshot");
        let anki_snap = load_anki_snapshot_cached(&anki_path).expect("anki snapshot");
        let cold_ms = t0.elapsed().as_millis();

        let t1 = std::time::Instant::now();
        let _fushi_hot = load_fushi_snapshot_cached(&fushi_path).expect("cached fushi");
        let _anki_hot = load_anki_snapshot_cached(&anki_path).expect("cached anki");
        let hot_us = t1.elapsed().as_micros();

        eprintln!(
            "LIVE CACHE SMOKE: cold={}ms hot={}us | fushi_events={} deduped={} books={} videos={} games={} en={} | anki_revs={} mined={}",
            cold_ms,
            hot_us,
            fushi_snap.events.len(),
            fushi_snap.deduped_rows,
            fushi_snap.book_count,
            fushi_snap.video_count,
            fushi_snap.game_count,
            fushi_snap.english_events,
            anki_snap.revs.len(),
            anki_snap.mined.len(),
        );
        assert!(fushi_snap.deduped_rows >= 100);
        assert!(fushi_snap.game_count >= 1);
        assert!(anki_snap.mined.len() > 1000);
        assert!(hot_us < 10_000, "hot cache lookup should take <10ms");
    }
}
