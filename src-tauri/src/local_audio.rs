use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use tauri::AppHandle;

use crate::anki;

const MAX_FALLBACK_MISS_CACHE: usize = 4096;
const MAX_RESPONSE_CACHE: usize = 4096;
static FALLBACK_MISSES: LazyLock<Mutex<(String, HashSet<String>)>> =
    LazyLock::new(|| Mutex::new((String::new(), HashSet::new())));
static RESPONSE_CACHE: LazyLock<Mutex<(String, HashMap<String, Vec<u8>>)>> =
    LazyLock::new(|| Mutex::new((String::new(), HashMap::new())));
static CACHED_DB: LazyLock<Mutex<Option<(String, Connection)>>> =
    LazyLock::new(|| Mutex::new(None));

fn response_cached(db_key: &str, url: &str) -> Option<Vec<u8>> {
    let guard = RESPONSE_CACHE.lock().unwrap();
    if guard.0 == db_key {
        guard.1.get(url).cloned()
    } else {
        None
    }
}

fn store_response_cache(db_key: &str, url: &str, bytes: &[u8]) {
    let mut guard = RESPONSE_CACHE.lock().unwrap();
    if guard.0 != db_key {
        guard.0 = db_key.to_string();
        guard.1.clear();
    } else if guard.1.len() >= MAX_RESPONSE_CACHE {
        guard.1.clear();
    }
    guard.1.insert(url.to_string(), bytes.to_vec());
}

fn with_cached_db<T>(app: &AppHandle, f: impl FnOnce(&Connection, &str) -> Option<T>) -> Option<T> {
    let path = db_path(app)?;
    let key = db_cache_key(&path);
    let mut guard = CACHED_DB.lock().unwrap();
    let needs_open = match guard.as_ref() {
        Some((cached_key, _)) => cached_key != &key,
        None => true,
    };
    if needs_open {
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        let _ = conn.pragma_update(None, "mmap_size", 268_435_456i64);
        let _ = conn.pragma_update(None, "cache_size", -32_768i64);
        *guard = Some((key.clone(), conn));
    }
    let (_, conn) = guard.as_ref()?;
    f(conn, &key)
}

fn fallback_miss_cached(db_key: &str, lower: &str) -> bool {
    let guard = FALLBACK_MISSES.lock().unwrap();
    guard.0 == db_key && guard.1.contains(lower)
}

fn record_fallback_miss(db_key: &str, lower: &str) {
    let mut guard = FALLBACK_MISSES.lock().unwrap();
    if guard.0 != db_key {
        guard.0 = db_key.to_string();
        guard.1.clear();
    } else if guard.1.len() >= MAX_FALLBACK_MISS_CACHE {
        guard.1.clear();
    }
    guard.1.insert(lower.to_string());
}

const DEFAULT_SOURCES: [&str; 10] = [
    "nhk16",
    "daijisen",
    "shinmeikai8",
    "jpod",
    "jpod_alternate",
    "taas",
    "ozk5",
    "forvo",
    "forvo_ext",
    "forvo_ext2",
];

const AUDIO_FILE_FILTER: &str = "(file LIKE '%.mp3' OR file LIKE '%.opus' OR file LIKE '%.ogg')";

const EMPTY_RESPONSE: &str = r#"{"type":"audioSourceList","audioSources":[]}"#;

fn db_path(app: &AppHandle) -> Option<PathBuf> {
    anki::load_config(app)
        .local_audio_path
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

fn katakana_to_hiragana(text: &str) -> String {
    text.chars()
        .map(|c| {
            let value = c as u32;
            if (0x30A1..=0x30F6).contains(&value) {
                char::from_u32(value - 0x60).unwrap()
            } else {
                c
            }
        })
        .collect()
}

fn query_param(uri: &str, key: &str) -> Option<String> {
    let query = uri.split_once('?').map(|(_, q)| q)?;
    let prefix = format!("{key}=");
    let value = query
        .split('&')
        .find_map(|p| p.strip_prefix(prefix.as_str()))?;
    Some(urlencoding::decode(value).ok()?.into_owned())
}

fn scheme_base() -> &'static str {
    if cfg!(windows) {
        "http://audio.localhost/"
    } else {
        "audio://localhost/"
    }
}

pub fn file_params(url: &str) -> Option<(String, String)> {
    if !url.starts_with("audio://localhost/") && !url.starts_with(scheme_base()) {
        return None;
    }
    Some((query_param(url, "source")?, query_param(url, "file")?))
}

pub fn source_list(app: &AppHandle, url: &str) -> Vec<u8> {
    lookup(app, url).unwrap_or_else(|| EMPTY_RESPONSE.as_bytes().to_vec())
}

fn db_cache_key(path: &std::path::Path) -> String {
    let stamp = std::fs::metadata(path)
        .ok()
        .map(|meta| {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            format!("{}:{mtime}", meta.len())
        })
        .unwrap_or_default();
    format!("{}|{stamp}", path.to_string_lossy())
}

fn lookup(app: &AppHandle, url: &str) -> Option<Vec<u8>> {
    let path = db_path(app)?;
    let key = db_cache_key(&path);
    if let Some(hit) = response_cached(&key, url) {
        return Some(hit);
    }
    let result = with_cached_db(app, |conn, db_key| lookup_in_with_key(conn, url, Some(db_key)))?;
    store_response_cache(&key, url, &result);
    Some(result)
}

fn english_title_case(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(text.len());
    out.extend(first.to_uppercase());
    out.push_str(chars.as_str());
    out
}

fn english_order_sql() -> &'static str {
    "CASE WHEN ?7 = 'en' AND LOWER(source) IN
         ('nhk16','daijisen','shinmeikai8','jpod','jpod_alternate','taas','ozk5') THEN 1 ELSE 0 END,
     CASE WHEN expression = ?1 THEN 0 WHEN expression = ?2 THEN 1 ELSE 2 END,
     CASE
         WHEN LOWER(source) = 'en_us' OR source LIKE 'OALD10%US%' OR source LIKE 'OALD10%美音%' THEN 0
         WHEN LOWER(source) = 'en_uk' OR source LIKE 'OALD10%UK%' OR source LIKE 'OALD10%英音%' THEN 1
         WHEN source LIKE '%美音%' THEN 2
         WHEN source LIKE '%英音%' THEN 3
         WHEN LOWER(source) = 'cambridge' THEN 4
         WHEN LOWER(source) = 'oxford' THEN 5
         WHEN LOWER(source) = 'ldoce' THEN 6
         WHEN LOWER(source) = 'collins' THEN 7
         WHEN LOWER(source) = 'mw' THEN 8
         WHEN LOWER(source) = 'wiktionary' THEN 9
         WHEN LOWER(source) = 'forvo' THEN 10
         ELSE 999
     END, source, display, file"
}

#[cfg(test)]
fn lookup_in(conn: &Connection, url: &str) -> Option<Vec<u8>> {
    lookup_in_with_key(conn, url, None)
}

fn lookup_in_with_key(conn: &Connection, url: &str, db_key: Option<&str>) -> Option<Vec<u8>> {
    let term = query_param(url, "term").unwrap_or_default();
    let reading = katakana_to_hiragana(&query_param(url, "reading").unwrap_or_default());

    let clean = term.trim_matches(|c:char| c.is_whitespace() || c.is_ascii_punctuation()
        || "“”‘’…。，！？、：；「」『』（）【】—–".contains(c));
    let has_case = clean.chars().any(|c| c.is_lowercase() || c.is_uppercase());
    let latin = has_case && clean.chars().all(|c| !c.is_alphabetic() || matches!(c, 'A'..='Z'|'a'..='z'|'\u{00c0}'..='\u{024f}'|'\u{1e00}'..='\u{1eff}'));
    let profile = query_param(url, "profile");
    let english = match profile.as_deref() {
        Some("ja") => false,
        Some("en") => true,
        _ => latin,
    };
    let mut sources = if english { vec![] } else { japanese_sources(conn, &term, &reading)? };
    if sources.is_empty() && !clean.is_empty() && (has_case || term != clean || profile.as_deref() == Some("en")) {
        let straight = clean.replace(['’','‘'], "'");
        let lower = straight.to_lowercase();
        let title = english_title_case(&lower);
        let upper = straight.to_uppercase();
        let order = english_order_sql();
        let profile_arg = profile.as_deref().unwrap_or("");
        // Use indexed exact lookup first so multi-GB databases avoid full table scans.
        let indexed_sql = format!(
            "SELECT source, display, file, expression, reading, 0 AS rank FROM entries
             WHERE expression IN (?1, ?2, ?3, ?4, ?5, ?6) AND {AUDIO_FILE_FILTER}
             ORDER BY {order}"
        );
        sources = query_sources(
            conn,
            &indexed_sql,
            vec![&term, clean, &straight, &lower, &title, &upper, profile_arg],
            english || latin,
        )?;
        let miss_key = term.to_lowercase();
        let already_missed = db_key.is_some_and(|key| fallback_miss_cached(key, &miss_key));
        if sources.is_empty() && !already_missed {
            let fallback_sql = format!(
                "SELECT source, display, file, expression, reading, 0 AS rank FROM entries
                 WHERE LOWER(expression) IN (LOWER(?1), LOWER(?2), LOWER(?3), ?4, LOWER(?5), LOWER(?6)) AND {AUDIO_FILE_FILTER}
                 ORDER BY {order}"
            );
            sources = query_sources(
                conn,
                &fallback_sql,
                vec![&term, clean, &straight, &lower, &title, &upper, profile_arg],
                english || latin,
            )?;
            if sources.is_empty() && let Some(key) = db_key {
                record_fallback_miss(key, &miss_key);
            }
        }
    }
    if sources.is_empty() && !matches!(profile.as_deref(), Some("ja" | "en")) && latin && !reading.is_empty() && reading != term {
        sources = japanese_sources(conn,&term,&reading)?;
    }
    serde_json::to_vec(&json!({"type":"audioSourceList","audioSources":sources})).ok()
}

fn japanese_sources(conn:&Connection, term:&str, reading:&str) -> Option<Vec<serde_json::Value>> {
    let sort_order = format!(
        "CASE source {}ELSE 999 END",
        DEFAULT_SOURCES
            .iter()
            .enumerate()
            .map(|(i, _)| format!("WHEN ? THEN {i} "))
            .collect::<String>()
    );
    let sql;
    let mut params: Vec<&str>;
    if reading.is_empty() {
        sql = format!(
            "SELECT source, display, file, expression, reading, 0 AS rank FROM entries
            WHERE expression = ? AND {AUDIO_FILE_FILTER}
            ORDER BY {sort_order}, reading;"
        );
        params = vec![term];
    } else {
        sql = format!(
            "SELECT source, display, file, expression, reading, CASE
                WHEN expression = ? AND (reading IS NULL OR reading = ?) THEN 0
                WHEN reading = ? THEN 1
                ELSE 2
            END AS rank FROM entries
            WHERE (expression = ? OR reading = ?) AND {AUDIO_FILE_FILTER}
            ORDER BY rank, {sort_order}, reading IS NULL, reading;"
        );
        params = vec![
            term,
            reading,
            reading,
            term,
            reading,
        ];
    }
    params.extend(DEFAULT_SOURCES);

    query_sources(conn,&sql,params,false)
}

fn english_name(source:&str,display:&str) -> String {
    let key = source.to_ascii_lowercase().replace('-',"_");
    let (base,accent) = if let Some(base)=key.strip_suffix("_us") {(base,"美音")}
        else if let Some(base)=key.strip_suffix("_uk").or_else(||key.strip_suffix("_gb")) {(base,"英音")}
        else {(key.as_str(),"")};
    let name = match base {
        "en" if !accent.is_empty() => "",
        "cambridge" => "Cambridge",
        "oxford" => "Oxford",
        "ldoce" => "Longman (LDOCE)",
        "collins" => "Collins",
        "mw" => "Merriam-Webster",
        "wiktionary" => "Wiktionary",
        "forvo" => "Forvo",
        _ => return format!("{source} {display}").trim().to_owned(),
    };
    let label = match display.to_ascii_lowercase().as_str() {
        "us"|"en_us"|"en-us"|"american" => "美音",
        "uk"|"gb"|"en_uk"|"en-uk"|"en-gb"|"british" => "英音",
        _ => display,
    };
    let mut parts=vec![];
    for part in [name,accent,label] {
        if !part.is_empty() && !parts.contains(&part) {parts.push(part);}
    }
    parts.join(" ")
}

fn query_sources(conn:&Connection,sql:&str,params:Vec<&str>,english:bool)->Option<Vec<serde_json::Value>> {
    let mut stmt = conn.prepare(sql).ok()?;
    let mut rows = stmt.query(rusqlite::params_from_iter(params.iter())).ok()?;
    let mut sources = Vec::new();
    while let Some(row) = rows.next().ok()? {
        let source: String = row.get(0).ok()?;
        let display = row.get::<_, Option<String>>(1).ok()?.unwrap_or_default();
        let file: String = row.get(2).ok()?;
        let expression: String = row.get(3).ok()?;
        let row_reading = row.get::<_, Option<String>>(4).ok()?.unwrap_or_default();
        let rank: i32 = row.get(5).ok()?;

        let name = if english {english_name(&source,&display)} else {match source.as_str() {
            "nhk16" => format!("NHK16 {display}"),
            "daijisen" => format!("Daijisen {display}"),
            "shinmeikai8" => format!("SMK8 {display}"),
            "jpod" => "JPod101".to_string(),
            "jpod_alternate" => "JPod101 Alt".to_string(),
            "taas" => "TAAS".to_string(),
            "ozk5" => format!("OZK5 {display}"),
            "forvo" => format!("Forvo ({display})"),
            "forvo_ext" => "Forvo Ext".to_string(),
            "forvo_ext2" => "Forvo Ext2".to_string(),
            _ => format!("{source} {display}"),
        }};
        let matched = match rank {
            1 => format!(" ({expression})"),
            2 => format!(" ({row_reading})"),
            _ => String::new(),
        };
        let audio_url = format!(
            "{}?source={}&file={}",
            scheme_base(),
            urlencoding::encode(&source),
            urlencoding::encode(&file)
        );
        sources.push(json!({ "name": format!("{}{matched}", name.trim()), "url": audio_url }));
    }
    Some(sources)
}

pub fn audio_format(bytes: &[u8]) -> (&'static str, &'static str) {
    if bytes.starts_with(b"OggS") {
        if bytes.windows(8).take(64).any(|w| w == b"OpusHead") {
            return ("opus", "audio/ogg");
        }
        return ("ogg", "audio/ogg");
    }
    ("mp3", "audio/mpeg")
}

pub fn audio_bytes(app: &AppHandle, source: &str, file: &str) -> Option<Vec<u8>> {
    with_cached_db(app, |conn, _| read_audio(conn, source, file))
}

fn read_audio(conn:&Connection,source:&str,file:&str) -> Option<Vec<u8>> {
    conn.query_row(
        "SELECT data FROM android WHERE source = ? AND file = ?;",
        rusqlite::params![source, file],
        |row| row.get::<_, Vec<u8>>(0),
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn database() -> Connection {
        let conn=Connection::open_in_memory().unwrap();
        conn.execute_batch("
            CREATE TABLE entries(source TEXT,display TEXT,file TEXT,expression TEXT,reading TEXT);
            CREATE TABLE android(source TEXT,file TEXT,data BLOB);
            INSERT INTO entries VALUES
            ('nhk16','1','1.mp3','花','はな'),
            ('jpod',NULL,'2.ogg','花','はな'),
            ('daijisen','2','3.opus','鼻','はな'),
            ('nhk16','4','4.mp3','花','か'),
            ('oxford','UK','a.mp3','hello',NULL),
            ('cambridge','US','a b.opus','hello',NULL),
            ('en_us',NULL,'c.ogg','Hello',NULL),
            ('MySource',NULL,'d.mp3','HELLO',NULL),
            ('mw',NULL,'e.txt','hello',NULL),
            ('forvo',NULL,'f.mp3','can''t',NULL);
            INSERT INTO android VALUES ('cambridge','a b.opus',X'4f676753');
        ").unwrap();
        conn
    }

    fn sources(conn:&Connection,url:&str)->Vec<Value>{
        let response:Value=serde_json::from_slice(&lookup_in(conn,url).unwrap()).unwrap();
        response["audioSources"].as_array().unwrap().clone()
    }

    #[test]
    fn ai_prefers_the_requested_language() {
        let conn = database();
        conn.execute_batch("INSERT INTO entries VALUES
            ('nhk16','1','ai.mp3','AI','えーあい'),
            ('en_us',NULL,'ai.ogg','AI',NULL),
            ('cambridge','UK','ai2.ogg','ai',NULL);").unwrap();
        let url = "local-audio://?term=AI&reading=エーアイ";
        assert_eq!(sources(&conn, &format!("{url}&profile=ja"))[0]["name"], "NHK16 1");
        assert_eq!(sources(&conn, &format!("{url}&profile=en"))[0]["name"], "美音");
        assert_eq!(sources(&conn, url)[0]["name"], "美音");
        assert_eq!(sources(&conn, "local-audio://?term=CAN’T&profile=en")[0]["name"], "Forvo");
    }

    #[test]
    fn japanese_rank_and_kana_are_preserved(){
        let conn=database();
        let rows=sources(&conn,"local-audio://?term=花&reading=ハナ");
        let names:Vec<_>=rows.iter().map(|v|v["name"].as_str().unwrap()).collect();
        assert_eq!(names,["NHK16 1","JPod101","Daijisen 2 (鼻)","NHK16 4 (か)"]);
        assert_eq!(sources(&conn,"local-audio://?term=花").len(),3);
    }

    #[test]
    fn english_case_punctuation_order_and_media(){
        let conn=database();
        let rows=sources(&conn,"local-audio://?term=%20“hELLo!”%20&reading=hELLo");
        let names:Vec<_>=rows.iter().map(|v|v["name"].as_str().unwrap()).collect();
        assert_eq!(names,["美音","Cambridge 美音","Oxford 英音","MySource"]);
        let (source,file)=file_params(rows[1]["url"].as_str().unwrap()).unwrap();
        assert_eq!(read_audio(&conn,&source,&file).unwrap(),b"OggS");
        assert_eq!(sources(&conn,"local-audio://?term=hello")[0]["name"],"Cambridge 美音");
        assert_eq!(sources(&conn,"local-audio://?term=CAN’T")[0]["name"],"Forvo");
        assert!(sources(&conn,"local-audio://?term=!!!").is_empty());
    }

    #[test]
    fn oald_and_bilingual_db_sources_prioritize_us_before_uk() {
        let conn = database();
        conn.execute_batch("INSERT INTO entries VALUES
            ('Longman LPD3 英音','UK','lpd_uk.mp3','water',NULL),
            ('Longman LPD3 美音','US','lpd_us.mp3','water',NULL),
            ('OALD10 2 UK (英音)','UK: /ˈwɔːtə(r)/','oald_uk.mp3','water',NULL),
            ('OALD10 1 US (美音)','US: /ˈwɔːtər/','oald_us.mp3','water',NULL);").unwrap();
        let rows = sources(&conn, "local-audio://?term=Water&profile=en");
        let names: Vec<_> = rows.iter().map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "OALD10 1 US (美音) US: /ˈwɔːtər/",
                "OALD10 2 UK (英音) UK: /ˈwɔːtə(r)/",
                "Longman LPD3 美音 US",
                "Longman LPD3 英音 UK"
            ]
        );
    }

    #[test]
    fn fallback_miss_cache_records_and_skips_repeated_full_scans() {
        let conn = database();
        let db_key = "test_db_miss_cache_v1";
        let miss: Value = serde_json::from_slice(
            &lookup_in_with_key(&conn, "local-audio://?term=nonexistentword&profile=en", Some(db_key)).unwrap(),
        )
        .unwrap();
        assert!(miss["audioSources"].as_array().unwrap().is_empty());
        assert!(fallback_miss_cached(db_key, "nonexistentword"));
        // Insert a weird mixed-case row that only LOWER() fallback would catch;
        // because the cache remembers the miss for db_key, it avoids rescanning.
        conn.execute_batch("INSERT INTO entries VALUES ('OALD10 1 US (美音)',NULL,'m.mp3','nOnExIsTeNtWoRd',NULL);")
            .unwrap();
        let cached: Value = serde_json::from_slice(
            &lookup_in_with_key(&conn, "local-audio://?term=nonexistentword&profile=en", Some(db_key)).unwrap(),
        )
        .unwrap();
        assert!(cached["audioSources"].as_array().unwrap().is_empty());
        // Different db_key invalidates the cache and finds the mixed-case entry.
        let fresh: Value = serde_json::from_slice(
            &lookup_in_with_key(&conn, "local-audio://?term=nonexistentword&profile=en", Some("test_db_miss_cache_v2")).unwrap(),
        )
        .unwrap();
        assert_eq!(fresh["audioSources"].as_array().unwrap().len(), 1);
    }
}
