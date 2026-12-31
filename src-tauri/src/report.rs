use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration as StdDuration, UNIX_EPOCH};

use chrono::{Datelike, Duration, Local, NaiveDate, TimeZone};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use crate::library;
use crate::statistics::{self, BookStatistics, ReadingDay};

#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    path: PathBuf,
    len: u64,
    modified_ns: u128,
    wal_len: u64,
    wal_modified_ns: u128,
}

impl FileStamp {
    fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        let modified_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut wal_os = path.as_os_str().to_os_string();
        wal_os.push("-wal");
        let wal_meta = fs::metadata(PathBuf::from(wal_os)).ok();
        let wal_len = wal_meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let wal_modified_ns = wal_meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Some(Self {
            path: path.to_path_buf(),
            len: meta.len(),
            modified_ns,
            wal_len,
            wal_modified_ns,
        })
    }
}

struct TempDbCopy {
    dir: PathBuf,
    db: PathBuf,
}

impl TempDbCopy {
    fn copy_from(src: &Path) -> Option<Self> {
        if !src.is_file() {
            return None;
        }
        let dir = std::env::temp_dir().join(format!("belldandy-report-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).ok()?;
        let name = src.file_name()?.to_string_lossy().into_owned();
        let db = dir.join(&name);
        if fs::copy(src, &db).is_err() {
            let _ = fs::remove_dir_all(&dir);
            return None;
        }
        for suffix in ["-wal", "-shm"] {
            let mut side = src.as_os_str().to_os_string();
            side.push(suffix);
            let side_path = PathBuf::from(side);
            if side_path.is_file()
                && fs::copy(&side_path, dir.join(format!("{name}{suffix}"))).is_err()
            {
                let _ = fs::remove_dir_all(&dir);
                return None;
            }
        }
        Some(Self { dir, db })
    }

    fn open_ro(&self) -> Option<Connection> {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
    }
}

impl Drop for TempDbCopy {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

enum SnapshotConn {
    Direct(Connection),
    // Declare `conn` BEFORE `_guard` so Rust closes the SQLite file handle BEFORE
    // TempDbCopy::drop removes the temp directory on Windows!
    TempCopy { conn: Connection, _guard: TempDbCopy },
}

impl SnapshotConn {
    /// Open a consistent read-only snapshot of a SQLite database without blocking forever:
    /// first try a direct read-only snapshot transaction with a short 150ms busy timeout
    /// (zero file/memory copy when the database is idle or in WAL mode). If the source
    /// process (e.g. running Anki Desktop) holds an incompatible lock, immediately fall
    /// back to a temporary read-only copy.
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
            // Probe readability with an immediate shared read lock; if Anki holds a lock, fail fast.
            if conn.execute_batch("BEGIN DEFERRED; SELECT 1 FROM sqlite_master LIMIT 1;").is_ok() {
                return Some(Self::Direct(conn));
            }
        }
        let guard = TempDbCopy::copy_from(src)?;
        let conn = guard.open_ro()?;
        let _ = conn.pragma_update(None, "query_only", true);
        Some(Self::TempCopy { conn, _guard: guard })
    }

    fn conn(&self) -> &Connection {
        match self {
            Self::Direct(c) => c,
            Self::TempCopy { conn, .. } => conn,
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
    pub sources: ReportSources,
    pub summary: ReportSummary,
    pub weekly_time: Vec<WeeklyTimePoint>,
    pub cumulative_time: Vec<CumulativeTimePoint>,
    pub weekly_mining: Vec<WeeklyMiningPoint>,
    pub reading_speed: Vec<ReadingSpeedPoint>,
    pub mining_sources: Vec<MiningSourceStat>,
    pub top_books: Vec<BookReportItem>,
}

#[derive(Default, Clone)]
struct DailyBucket {
    anki_sec: f64,
    reading_sec: f64,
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

fn ms_to_shifted_date(ms: i64, day_start_hour: i32) -> Option<NaiveDate> {
    let dt = Local.timestamp_millis_opt(ms).earliest()?;
    Some((dt - Duration::hours(i64::from(day_start_hour))).date_naive())
}

fn ms_to_shifted_date_minutes(ms: i64, reset_minutes: i64) -> Option<NaiveDate> {
    let dt = Local.timestamp_millis_opt(ms).earliest()?;
    Some((dt - Duration::minutes(reset_minutes)).date_naive())
}

fn today_shifted(day_start_hour: i32) -> NaiveDate {
    (Local::now() - Duration::hours(i64::from(day_start_hour))).date_naive()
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

fn guess_book_language(title: &str, metadata_lang: Option<&str>) -> &'static str {
    if let Some(lang) = metadata_lang.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = lang.to_lowercase();
        if lower == "en" || lower.starts_with("en-") || lower.starts_with("en_") {
            return "en";
        }
        if lower == "ja"
            || lower.starts_with("ja-")
            || lower.starts_with("ja_")
            || lower == "jp"
            || lower == "jpn"
        {
            return "ja";
        }
        return "other";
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

    let mut stmt = conn
        .prepare(
            "SELECT media_kind, media_key, title, start_at, date_key, duration_ms, chars, profile_id FROM study_segments",
        )
        .ok()?;
    let mut raw_rows: Vec<(String, String, String, i64, String, i64, i64, i64)> = Vec::new();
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

    // Only deduplicate legacy rows against active-profile rows using an exact cross-profile
    // migration signature (timestamped segments within 5s bucket + matching duration & chars,
    // or matching date_key + media_key when start_at is absent). Never discard distinct events
    // belonging to the same active profile!
    let mut active_sigs: HashSet<(String, String, String, i64, i64, i64)> = HashSet::new();
    let mut events: Vec<FushiEvent> = Vec::with_capacity(raw_rows.len());
    let mut deduped_rows = 0usize;
    let mut book_titles: HashSet<String> = HashSet::new();
    let mut video_titles: HashSet<String> = HashSet::new();
    let mut game_titles: HashSet<String> = HashSet::new();
    let mut english_events = 0usize;

    for (kind, media_key, title, start_at, date_key, dur_ms, chars, profile_id) in raw_rows {
        if tombstones.contains(&(profile_id, kind.clone(), media_key.clone())) {
            continue;
        }
        let is_active_profile = active_profiles.contains(&profile_id);
        let time_bucket = if start_at > 0 { start_at / 5_000 } else { -1 };
        let sig_date = if start_at > 0 { String::new() } else { date_key.clone() };
        let sig = (kind.clone(), title.clone(), sig_date, time_bucket, dur_ms, chars);
        if is_active_profile {
            active_sigs.insert(sig);
        } else if start_at > 0 && active_sigs.contains(&sig) {
            deduped_rows += 1;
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
/// as `BookStatistics` entries so Belldandy's Daily Goal & Daily Statistics include Fushi!
#[tauri::command(async)]
pub fn load_fushi_statistics(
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

    // Group strictly by (media_kind, media_key, language) so Svelte keys are guaranteed unique
    // and games merge study_segments (chars) + galgame_sessions (duration) cleanly by game_id.
    type ItemKey = (&'static str, String, &'static str);
    let mut grouped: HashMap<ItemKey, (String, BTreeMap<String, (f64, i64)>)> = HashMap::new();

    for ev in &snap.events {
        if ev.duration_sec <= 0.0 && ev.chars <= 0 {
            continue;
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
        let day_entry = entry.1.entry(date_key).or_insert((0.0, 0));
        day_entry.0 += ev.duration_sec;
        day_entry.1 += ev.chars;
    }

    grouped
        .into_iter()
        .map(|((kind, key, lang), (title, day_map))| {
            let days = day_map
                .into_iter()
                .filter(|(_, (sec, chars))| *sec > 0.0 || *chars > 0)
                .map(|(date_key, (reading_time, characters_read))| ReadingDay {
                    date_key,
                    characters_read,
                    reading_time,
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

#[tauri::command(async)]
pub fn build_learning_report(
    app: AppHandle,
    language: Option<String>,
    day_start_hour: Option<i32>,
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
    let reset_hour = day_start_hour.unwrap_or(5).clamp(0, 12);
    let reset_minutes = i64::from(reset_hour) * 60;
    let use_anki = include_anki.unwrap_or(true);
    let use_fushi = include_fushi.unwrap_or(true);

    let mut daily: BTreeMap<NaiveDate, DailyBucket> = BTreeMap::new();
    // (stable_key, lang, origin, media_kind) -> (title, sec, chars)
    let mut book_totals: HashMap<(String, String, String, String), (String, f64, i64)> =
        HashMap::new();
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
        let sessions = statistics::load(&path);
        if sessions.is_empty() {
            continue;
        }
        let has_audio = path.join("sasayaki_match.json").is_file()
            || path.join("sasayaki_playback.json").is_file();
        let media_kind = if has_audio { "audiobook" } else { "book" };
        let book_key = meta.folder.clone();
        let mut had_activity = false;
        for change in sessions.values() {
            let Some(session) = &change.value else {
                continue;
            };
            if session.reading_time <= 0.0 && session.characters_read <= 0 {
                continue;
            }
            had_activity = true;
            let date = statistics::StatisticsDay::date(
                library::ms_to_apple(session.started_at),
                reset_minutes,
            );
            let bucket = daily.entry(date).or_default();
            if has_audio {
                bucket.audiobook_sec += session.reading_time;
            } else {
                bucket.reading_sec += session.reading_time;
            }
            if session.characters_read > 0 {
                bucket.chars += session.characters_read;
                if session.reading_time >= 10.0 {
                    bucket.speed_chars += session.characters_read;
                    bucket.speed_sec += session.reading_time;
                }
            }
            let entry_book = book_totals
                .entry((
                    book_key.clone(),
                    book_lang.to_string(),
                    "Belldandy".to_string(),
                    media_kind.to_string(),
                ))
                .or_insert_with(|| (title.clone(), 0.0, 0));
            entry_book.1 += session.reading_time;
            entry_book.2 += session.characters_read;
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
                ms_to_shifted_date(ev.start_at_ms, reset_hour)
            } else {
                ev.fallback_date
            };
            let Some(date) = date else {
                continue;
            };
            let bucket = daily.entry(date).or_default();
            match ev.media_kind {
                "book" => {
                    bucket.reading_sec += ev.duration_sec;
                    if ev.chars > 0 {
                        bucket.chars += ev.chars;
                        if ev.duration_sec >= 10.0 {
                            bucket.speed_chars += ev.chars;
                            bucket.speed_sec += ev.duration_sec;
                        }
                    }
                    let entry = book_totals
                        .entry((
                            ev.media_key.clone(),
                            ev.language.to_string(),
                            "Fushi".to_string(),
                            "book".to_string(),
                        ))
                        .or_insert_with(|| (ev.title.clone(), 0.0, 0));
                    entry.1 += ev.duration_sec;
                    entry.2 += ev.chars;
                }
                "audiobook" => {
                    bucket.audiobook_sec += ev.duration_sec;
                    if ev.chars > 0 {
                        bucket.chars += ev.chars;
                        if ev.duration_sec >= 10.0 {
                            bucket.speed_chars += ev.chars;
                            bucket.speed_sec += ev.duration_sec;
                        }
                    }
                    let entry = book_totals
                        .entry((
                            ev.media_key.clone(),
                            ev.language.to_string(),
                            "Fushi".to_string(),
                            "audiobook".to_string(),
                        ))
                        .or_insert_with(|| (ev.title.clone(), 0.0, 0));
                    entry.1 += ev.duration_sec;
                    entry.2 += ev.chars;
                }
                "video" => {
                    bucket.video_sec += ev.duration_sec;
                }
                "game" => {
                    bucket.game_sec += ev.duration_sec;
                    if ev.chars > 0 {
                        bucket.chars += ev.chars;
                    }
                    let entry = book_totals
                        .entry((
                            ev.media_key.clone(),
                            ev.language.to_string(),
                            "Fushi".to_string(),
                            "game".to_string(),
                        ))
                        .or_insert_with(|| (ev.title.clone(), 0.0, 0));
                    entry.1 += ev.duration_sec;
                    entry.2 += ev.chars;
                }
                _ => {}
            }
        }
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
            let Some(date) = ms_to_shifted_date(rev.rev_ms, reset_hour) else {
                continue;
            };
            daily.entry(date).or_default().anki_sec += rev.sec;
        }
        for note in &snap.mined {
            if !matches_lang_filter(note.lang, lang_filter) {
                continue;
            }
            let Some(date) = ms_to_shifted_date(note.nid_ms, reset_hour) else {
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
        reset_hour,
        today_shifted(reset_hour),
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
    day_start_hour: i32,
    today: NaiveDate,
    sources: ReportSources,
    daily: &BTreeMap<NaiveDate, DailyBucket>,
    book_totals: &HashMap<(String, String, String, String), (String, f64, i64)>,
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
        audiobook_sec += b.audiobook_sec;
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
            recent4w_sec += b.anki_sec + b.reading_sec + b.audiobook_sec + b.video_sec + b.game_sec;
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
                w_audio += b.audiobook_sec;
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
            let m_audio = w_audio / 60.0 / d_f;
            let m_video = w_video / 60.0 / d_f;
            let m_game = w_game / 60.0 / d_f;
            let m_total = m_anki + m_read + m_audio + m_video + m_game;

            weekly_time.push(WeeklyTimePoint {
                week_start: wk_start.format("%Y-%m-%d").to_string(),
                days: span_days,
                anki: round1(m_anki),
                reading: round1(m_read),
                audiobook: round1(m_audio),
                video: round1(m_video),
                game: round1(m_game),
                total: round1(m_total),
            });

            cum_anki += w_anki / 3600.0;
            cum_read += w_read / 3600.0;
            cum_audio += w_audio / 3600.0;
            cum_video += w_video / 3600.0;
            cum_game += w_game / 3600.0;
            cumulative_time.push(CumulativeTimePoint {
                date: wk_end.format("%Y-%m-%d").to_string(),
                anki: round2(cum_anki),
                reading: round2(cum_read),
                audiobook: round2(cum_audio),
                video: round2(cum_video),
                game: round2(cum_game),
                total: round2(cum_anki + cum_read + cum_audio + cum_video + cum_game),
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

    let total_sec = anki_sec + reading_sec + audiobook_sec + video_sec + game_sec;
    let peak_week_avg_min = weekly_time
        .iter()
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
        .filter(|(_, (_, sec, chars))| *sec >= 60.0 || *chars >= 500)
        .map(|((_, lang, origin, kind), (title, sec, chars))| {
            let sec = *sec;
            let chars = *chars;
            let hours = sec / 3600.0;
            let speed_cph = if hours > 0.05 && chars > 0 {
                (chars as f64 / hours).round()
            } else {
                0.0
            };
            BookReportItem {
                title: title.clone(),
                language: lang.clone(),
                hours: round2(hours),
                chars,
                speed_cph,
                origin: origin.clone(),
                media_kind: kind.clone(),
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
        day_start_hour,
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
) -> Result<String, String> {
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
  .meta {{ color:var(--muted); font-size:13px; margin:0 0 14px; }}
  .kpis {{ display:flex; flex-wrap:wrap; gap:18px; margin:12px 0 16px; font-size:14px; font-weight:600; }}
  .kpis span b {{ color:#111827; }}
  .legend {{ display:flex; flex-wrap:wrap; gap:14px; align-items:center; font-size:13px; margin:10px 0 14px; color:#374151; }}
  .legend i {{ display:inline-block; width:11px; height:11px; border-radius:2px; margin-right:5px; vertical-align:-1px; }}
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
  <p class="meta">{start} — {end} · 共 {days} 天 · 日切点 {hour:02}:00 · 每周日均分钟与累计学习小时</p>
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
const showTip = (e, html) => {{ tip.innerHTML = html; tip.style.display = 'block'; tip.style.left = Math.min(window.innerWidth - 260, e.clientX + 14) + 'px'; tip.style.top = Math.max(10, e.clientY - 24) + 'px'; }};
const hideTip = () => {{ tip.style.display = 'none'; }};
const S = R.summary;
document.getElementById('time-kpis').innerHTML = `
  <span>全期日均 <b>${{S.dailyAvgMin}} 分钟</b></span>
  <span>最近 4 周 <b>${{S.recent4wAvgMin}} 分钟/天</b></span>
  <span>峰值周 <b>${{S.peakWeekAvgMin}} 分钟/天</b></span>
  <span>总累计 <b>${{S.totalHours}} 小时</b></span>
  <span>背单词 <b>${{S.ankiHours}} h</b></span>
  <span>读小说 <b>${{S.readingHours}} h</b></span>
  <span>听有声书 <b>${{S.audiobookHours}} h</b></span>
  <span>看番 <b>${{S.videoHours}} h</b></span>
  <span>Galgame <b>${{S.gameHours}} h</b></span>
`;
const seriesDefs = [
  {{ key:'anki', label:'背单词', color:'#4da3ff' }},
  {{ key:'video', label:'看番', color:'#f59e56' }},
  {{ key:'reading', label:'读轻小说', color:'#76d18a' }},
  {{ key:'audiobook', label:'听有声书', color:'#b088f9' }},
  {{ key:'game', label:'Galgame', color:'#f472b6' }},
];
document.getElementById('time-legend').innerHTML = seriesDefs.map(s => `<span><i style="background:${{s.color}}"></i>${{s.label}}</span>`).join('') + '<span><i style="background:#111827;height:2px;vertical-align:3px"></i>总计</span>';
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
function renderStacked(svgId, rows, keys, unit, xKey) {{
  const svg = document.getElementById(svgId);
  if (!rows.length) {{ svg.innerHTML = '<text x="460" y="130" text-anchor="middle" fill="#9ca3af" font-size="13">暂无数据</text>'; return; }}
  const W=920, H=svg.viewBox.baseVal.height, ml=52, mr=22, mt=16, mb=34;
  const cw=W-ml-mr, ch=H-mt-mb;
  const maxY = Math.max(1, ...rows.map(r => r.total)) * 1.12;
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
      const upper = top.map((v, i) => [xAt(i), yAt(v)]);
      const lower = prevTop.map((v, i) => [xAt(i), yAt(v)]).reverse();
      const d = smoothPath(upper) + ` L${{lower[0][0].toFixed(1)}},${{lower[0][1].toFixed(1)}} ` + smoothPath(lower).replace(/^M[^ ]+/, '') + ' Z';
      out += `<path d="${{d}}" fill="${{s.color}}" fill-opacity="0.72"/>`;
      prevTop = top;
    }}
    const totalPts = rows.map((r, i) => [xAt(i), yAt(r.total)]);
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
      const lines = keys.filter(k => r[k.key] > 0).map(k => `${{k.label}}: <b>${{r[k.key]}} ${{unit}}</b>`).join('<br>');
      showTip(e, `<b>${{r[xKey]}}</b><br>${{lines}}<br>总计: <b>${{r.total}} ${{unit}}</b>`);
    }});
    rect.addEventListener('mouseleave', hideTip);
  }});
}}
renderStacked('weekly-time-svg', R.weeklyTime, seriesDefs, '分钟/天', 'weekStart');
renderStacked('cum-time-svg', R.cumulativeTime, seriesDefs, '小时', 'date');
renderStacked('mining-svg', R.weeklyMining, [{{key:'ja',label:'日语 Lapis',color:'#4da3ff'}},{{key:'en',label:'英语 Mining',color:'#76d18a'}}], '条/天', 'weekStart');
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
        hour = report.day_start_hour,
    );
    let path = PathBuf::from(&output_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(&path, html).map_err(|e| e.to_string())?;
    if open_after.unwrap_or(true) {
        let _ = open::that(&path);
    }
    Ok(output_path)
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
        profile_langs.insert(2, "en".to_string());
        profile_langs.insert(4, "ja".to_string());
        let book_profiles = HashMap::new();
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
    fn report_aggregation_computes_weekly_and_cumulative_totals() {
        let mut daily = BTreeMap::new();
        let d1 = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap(); // Monday
        let d2 = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        daily.insert(
            d1,
            DailyBucket {
                anki_sec: 3600.0,
                reading_sec: 1800.0,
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
                audiobook_sec: 3600.0,
                mined_ja: 10,
                ..Default::default()
            },
        );
        let report = assemble_report(
            "ja",
            5,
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
        assert_eq!(report.summary.total_days, 2);
        assert_eq!(report.summary.anki_hours, 1.5);
        assert_eq!(report.summary.reading_hours, 0.5);
        assert_eq!(report.summary.audiobook_hours, 1.0);
        assert_eq!(report.summary.total_hours, 3.0);
        assert_eq!(report.summary.daily_avg_min, 90.0);
        assert_eq!(report.summary.avg_speed_cph, 12000.0);
        assert_eq!(report.weekly_time.len(), 1);
        assert_eq!(report.cumulative_time[0].total, 3.0);

        let out = std::env::temp_dir().join(format!(
            "belldandy-report-test-{}.html",
            uuid::Uuid::new_v4()
        ));
        export_learning_report_html(report, out.to_string_lossy().into_owned(), Some(false))
            .unwrap();
        let html = fs::read_to_string(&out).unwrap();
        let _ = fs::remove_file(&out);
        assert!(!html.contains("collection.anki2"));
        assert!(!html.contains("fushi.db"));
        assert!(html.contains("Belldandy 日语学习时间趋势"));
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
