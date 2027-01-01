use std::collections::HashSet;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::Fallible;
use crate::dict::LookupState;
use crate::profiles::{Profile, Profiles};

const MANIFEST_FILE: &str = ".belldandy-backup.json";
const FUSHI_EXPORT_MARKER: &str = ".belldandy-fushi-export.json";
const PROFILES_BACKUP_DIR: &str = ".belldandy-profiles";
const EN_DICT_FILES: &[&str] = &["dict_config.json", "collapsed.json"];

#[derive(Serialize, Deserialize)]
struct BackupManifest {
    version: u32,
    folder: String,
}

#[derive(Serialize, Deserialize)]
struct FushiExportMarker {
    version: u32,
    purpose: String,
    include_epubs: bool,
    language: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FushiExportSummary {
    pub exported_books: usize,
    pub archived_books: usize,
    pub included_epubs: usize,
    pub total_sessions: usize,
    pub archive_bytes: u64,
    pub language: String,
}

fn storage_dir(app: &AppHandle, folder: &str) -> Result<PathBuf, String> {
    match folder {
        "Books" => Ok(crate::library::books_dir(app)),
        "Dictionaries" => Ok(crate::dict::dictionaries_dir(app)),
        _ => Err(format!("unsupported backup folder: {folder}")),
    }
}

fn archive_name(path: &Path, root: &Path) -> Fallible<String> {
    Ok(path
        .strip_prefix(root)?
        .to_string_lossy()
        .replace('\\', "/"))
}

fn add_directory(
    writer: &mut ZipWriter<BufWriter<fs::File>>,
    root: &Path,
    directory: &Path,
    options: SimpleFileOptions,
) -> Fallible {
    let mut entries: Vec<_> = fs::read_dir(directory)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let path = entry.path();
        let name = archive_name(&path, root)?;
        if path.is_dir() {
            writer.add_directory(&name, options)?;
            add_directory(writer, root, &path, options)?;
        } else if path.is_file() {
            writer.start_file(&name, options)?;
            io::copy(&mut fs::File::open(&path)?, writer)?;
        }
    }
    Ok(())
}

fn add_profile_dict_configs(
    writer: &mut ZipWriter<BufWriter<fs::File>>,
    profiles_root: &Path,
    options: SimpleFileOptions,
) -> Fallible {
    let en_dir = Profile::En.dict_dir(profiles_root);
    let mut added_dir = false;
    for file in EN_DICT_FILES {
        let path = en_dir.join(file);
        if path.is_file() {
            if !added_dir {
                writer.add_directory(format!("{PROFILES_BACKUP_DIR}/en"), options)?;
                added_dir = true;
            }
            writer.start_file(format!("{PROFILES_BACKUP_DIR}/en/{file}"), options)?;
            io::copy(&mut fs::File::open(&path)?, writer)?;
        }
    }
    Ok(())
}

fn archive_directory(
    root: &Path,
    folder: &str,
    profiles_root: Option<&Path>,
    destination: &Path,
) -> Fallible {
    let temporary = destination.with_file_name(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let result = (|| -> Fallible {
        let mut writer = ZipWriter::new(BufWriter::new(fs::File::create(&temporary)?));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let manifest = serde_json::to_vec(&BackupManifest {
            version: 1,
            folder: folder.to_string(),
        })?;
        writer.start_file(MANIFEST_FILE, options)?;
        writer.write_all(&manifest)?;
        if root.exists() {
            add_directory(&mut writer, root, root, options)?;
        }
        if folder == "Dictionaries"
            && let Some(profiles_root) = profiles_root
        {
            add_profile_dict_configs(&mut writer, profiles_root, options)?;
        }
        writer.finish()?.into_inner()?.sync_all()?;
        crate::library::rename_retrying(&temporary, destination)?;
        Ok(())
    })();
    if result.is_err() {
        fs::remove_file(&temporary).ok();
    }
    result
}

fn json_file_has_entries(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    match val {
        serde_json::Value::Object(map) => !map.is_empty(),
        serde_json::Value::Array(arr) => !arr.is_empty(),
        _ => false,
    }
}

fn dir_contains_dictionary(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        let p = entry.path();
        p.is_dir() && p.join("index.json").is_file()
    })
}

fn looks_like_dictionaries(restored: &Path) -> bool {
    if [
        "Term",
        "Frequency",
        "Pitch",
        "Kanji",
        "term",
        "frequency",
        "pitch",
        "kanji",
    ]
    .iter()
    .any(|dir| dir_contains_dictionary(&restored.join(dir)))
    {
        return true;
    }
    let config_path = restored.join("config.json");
    if let Ok(bytes) = fs::read(&config_path)
        && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes)
        && let Some(obj) = val.as_object()
    {
        let has_configured = [
            "termDictionaries",
            "frequencyDictionaries",
            "pitchDictionaries",
            "kanjiDictionaries",
        ]
        .iter()
        .any(|k| obj.get(*k).and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty()));
        if has_configured {
            return true;
        }
    }
    json_file_has_entries(&restored.join("collapsed.json"))
}

fn looks_like_books(restored: &Path) -> bool {
    if [
        "shelves.json",
        "shelf_orders.json",
        "series.json",
        ".shelves.json",
        ".series.json",
    ]
    .iter()
    .any(|file| json_file_has_entries(&restored.join(file)))
    {
        return true;
    }
    let archive_dir = restored.join("statistics_archive");
    if let Ok(entries) = fs::read_dir(&archive_dir)
        && entries.filter_map(Result::ok).any(|entry| {
            let p = entry.path();
            p.is_dir()
                && (p.join("metadata.json").is_file() || p.join("statistics.json").is_file())
        })
    {
        return true;
    }
    let Ok(entries) = fs::read_dir(restored) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        let p = entry.path();
        p.is_dir() && p.join("metadata.json").is_file()
    })
}

fn validate_restored_folder(restored: &Path, expected: &str) -> Result<(), String> {
    if restored.join(FUSHI_EXPORT_MARKER).is_file() {
        return Err(
            "This archive is a Fushi reading-records export and cannot be restored as a full Belldandy backup."
                .to_string(),
        );
    }
    let manifest_path = restored.join(MANIFEST_FILE);
    let mut had_manifest = false;
    if manifest_path.is_file() {
        let data = fs::read(&manifest_path)
            .map_err(|_| "Invalid backup archive: unreadable manifest".to_string())?;
        let manifest: BackupManifest = serde_json::from_slice(&data)
            .map_err(|_| "Invalid backup archive: malformed manifest".to_string())?;
        if manifest.folder != expected {
            return Err(format!(
                "Backup archive is for {}, not {}",
                manifest.folder, expected
            ));
        }
        fs::remove_file(&manifest_path).ok();
        had_manifest = true;
    }

    let is_dict = looks_like_dictionaries(restored);
    let is_books = looks_like_books(restored);
    let has_expected_payload = match expected {
        "Books" => is_books,
        "Dictionaries" => is_dict,
        _ => false,
    };
    if had_manifest {
        if has_expected_payload {
            return Ok(());
        }
        let empty = fs::read_dir(restored)
            .map(|it| {
                it.filter_map(Result::ok)
                    .all(|entry| entry.file_name() == PROFILES_BACKUP_DIR)
            })
            .unwrap_or(true);
        return if empty {
            Err("Backup archive is empty".to_string())
        } else {
            Err(format!(
                "Invalid backup archive: does not contain valid {expected} data"
            ))
        };
    }

    match expected {
        "Books" if is_dict && !is_books => {
            Err("Backup archive is for Dictionaries, not Books".to_string())
        }
        "Dictionaries" if is_books && !is_dict => {
            Err("Backup archive is for Books, not Dictionaries".to_string())
        }
        _ if !is_dict && !is_books => {
            let empty = fs::read_dir(restored)
                .map(|mut it| it.next().is_none())
                .unwrap_or(true);
            if empty {
                Err("Backup archive is empty".to_string())
            } else {
                Err(format!(
                    "Unrecognized backup archive: does not look like a valid {expected} backup"
                ))
            }
        }
        _ => Ok(()),
    }
}

fn snapshot_profile_dict_configs(profiles_root: &Path, backup_dir: &Path) -> Fallible<bool> {
    let target_en = Profile::En.dict_dir(profiles_root);
    let mut copied_any = false;
    for file in EN_DICT_FILES {
        let src = target_en.join(file);
        if src.is_file() {
            if !copied_any {
                fs::create_dir_all(backup_dir)?;
                copied_any = true;
            }
            fs::copy(&src, backup_dir.join(file))?;
        }
    }
    Ok(copied_any)
}

fn rollback_profile_dict_configs(profiles_root: &Path, prev_en: &Path) -> Fallible {
    let target_en = Profile::En.dict_dir(profiles_root);
    for file in EN_DICT_FILES {
        let dst = target_en.join(file);
        let prev = prev_en.join(file);
        if prev.is_file() {
            fs::create_dir_all(&target_en)?;
            let tmp = target_en.join(format!(".{file}.rollback.tmp"));
            fs::copy(&prev, &tmp)?;
            crate::library::rename_retrying(&tmp, &dst)?;
        } else if dst.is_file() {
            fs::remove_file(&dst)?;
        }
    }
    Ok(())
}

fn apply_profile_dict_configs(
    staged_profiles: Option<&Path>,
    profiles_root: &Path,
) -> Fallible {
    let target_en = Profile::En.dict_dir(profiles_root);
    let backup_en = staged_profiles.map(|root| root.join("en"));
    if let Some(backup_en) = backup_en.filter(|dir| dir.is_dir()) {
        fs::create_dir_all(&target_en)?;
        for file in EN_DICT_FILES {
            let src = backup_en.join(file);
            let dst = target_en.join(file);
            if src.is_file() {
                let tmp = target_en.join(format!(".{file}.{}.tmp", uuid::Uuid::new_v4().simple()));
                fs::copy(&src, &tmp)?;
                if let Err(error) = crate::library::rename_retrying(&tmp, &dst) {
                    fs::remove_file(&tmp).ok();
                    return Err(error.into());
                }
            } else if dst.is_file() {
                fs::remove_file(&dst)?;
            }
        }
    } else {
        // Legacy Dictionaries archive without Profiles/en: clear stale EN dict overrides
        // so English profile reconciles cleanly against the restored Dictionaries folder.
        for file in EN_DICT_FILES {
            let dst = target_en.join(file);
            if dst.is_file() {
                fs::remove_file(&dst)?;
            }
        }
    }
    Ok(())
}

fn restore_archive(
    archive_path: &Path,
    destination: &Path,
    folder: &str,
    profiles_root: Option<&Path>,
) -> Fallible {
    let staging = destination.with_file_name(format!(".restore-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&staging)?;
    let restored = staging.join("restored");
    let previous = staging.join("previous");
    let prev_profiles_en = staging.join("prev-profiles-en");
    let result = (|| -> Fallible {
        fs::create_dir(&restored)?;
        ZipArchive::new(fs::File::open(archive_path)?)?.extract(&restored)?;
        validate_restored_folder(&restored, folder)?;
        let staged_profiles = restored.join(PROFILES_BACKUP_DIR);
        let moved_profiles = if staged_profiles.exists() {
            let target = staging.join(PROFILES_BACKUP_DIR);
            crate::library::rename_retrying(&staged_profiles, &target)?;
            Some(target)
        } else {
            None
        };
        if folder == "Dictionaries"
            && let Some(profiles_root) = profiles_root
        {
            snapshot_profile_dict_configs(profiles_root, &prev_profiles_en)?;
        }
        if destination.exists() {
            crate::library::rename_retrying(destination, &previous)?;
        }
        if let Err(error) = crate::library::rename_retrying(&restored, destination) {
            if previous.exists() {
                crate::library::rename_retrying(&previous, destination).map_err(|rollback| {
                    format!(
                        "Restore failed ({error}); previous data remains at {} ({rollback})",
                        previous.display()
                    )
                })?;
            }
            return Err(error.into());
        }
        if folder == "Dictionaries"
            && let Some(profiles_root) = profiles_root
            && let Err(error) = apply_profile_dict_configs(moved_profiles.as_deref(), profiles_root)
        {
            let _ = rollback_profile_dict_configs(profiles_root, &prev_profiles_en);
            let failed_dest = staging.join("failed-dest");
            let _ = crate::library::rename_retrying(destination, &failed_dest);
            if previous.exists() {
                let _ = crate::library::rename_retrying(&previous, destination);
            }
            return Err(error);
        }
        Ok(())
    })();
    if result.is_ok() || !previous.exists() {
        fs::remove_dir_all(&staging).ok();
    }
    result
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn confined_canonical(books_canon: &Path, path: &Path) -> Option<PathBuf> {
    if is_symlink(path) {
        return None;
    }
    let canon = fs::canonicalize(path).ok()?;
    canon.starts_with(books_canon).then_some(canon)
}

fn normalize_zip_entry(name: &str) -> Option<String> {
    let clean = name.replace('\\', "/");
    let trimmed = clean.trim_start_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return None;
        }
    }
    Some(trimmed.to_string())
}

fn write_confined_file(
    writer: &mut ZipWriter<BufWriter<fs::File>>,
    books_canon: &Path,
    src: &Path,
    zip_name: &str,
    seen: &mut HashSet<String>,
    options: SimpleFileOptions,
) -> Fallible<bool> {
    let Some(canon) = confined_canonical(books_canon, src) else {
        return Ok(false);
    };
    if !canon.is_file() {
        return Ok(false);
    }
    let Some(entry_name) = normalize_zip_entry(zip_name) else {
        return Ok(false);
    };
    if !seen.insert(entry_name.to_ascii_lowercase()) {
        return Ok(false);
    }
    writer.start_file(&entry_name, options)?;
    io::copy(&mut fs::File::open(&canon)?, writer)?;
    Ok(true)
}

fn count_sessions_in_raw_statistics(bytes: &[u8]) -> Result<usize, String> {
    let val = serde_json::from_slice::<serde_json::Value>(bytes)
        .map_err(|e| format!("Malformed statistics.json: {e}"))?;
    match val {
        serde_json::Value::Object(map) => Ok(map
            .values()
            .filter(|entry| {
                let session = entry.get("value").unwrap_or(entry);
                let Some(obj) = session.as_object() else {
                    return false;
                };
                let reading_time = obj
                    .get("readingTime")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
                let chars = obj
                    .get("charactersRead")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                reading_time > 0.0 || chars > 0
            })
            .count()),
        // Support legacy daily-array statistics format (which Fushi's Hoshi importer parses directly).
        serde_json::Value::Array(days) => Ok(days
            .iter()
            .filter(|entry| {
                let Some(obj) = entry.as_object() else {
                    return false;
                };
                let reading_time = obj
                    .get("readingTime")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0);
                let chars = obj
                    .get("charactersRead")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                reading_time > 0.0 || chars > 0
            })
            .count()),
        _ => Err("Unsupported statistics.json root type".to_string()),
    }
}

fn locate_book_epub(
    dir: &Path,
    dir_canon: &Path,
    meta: &crate::library::BookMetadata,
) -> Result<Option<PathBuf>, String> {
    if meta.epub_removed == Some(true) {
        return Ok(None);
    }
    if let Some(ref rel) = meta.epub {
        let candidate = dir.join(rel);
        if let Some(canon) = confined_canonical(dir_canon, &candidate)
            && canon.is_file()
            && canon
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("epub"))
        {
            return Ok(Some(canon));
        }
        // Do not silently substitute a different EPUB if metadata points to a missing/escaped file.
        return Ok(None);
    }
    let mut candidates = Vec::new();
    let entries = fs::read_dir(dir).map_err(|e| e.to_string())?;
    for entry in entries.filter_map(Result::ok) {
        let p = entry.path();
        if let Some(canon) = confined_canonical(dir_canon, &p)
            && canon.is_file()
            && canon
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("epub"))
        {
            candidates.push(canon);
        }
    }
    match candidates.len() {
        0 => Ok(None),
        1 => Ok(candidates.into_iter().next()),
        count => Err(format!(
            "Ambiguous EPUB export for \"{}\": metadata.epub is unset and {} .epub files exist in folder",
            crate::library::display_title(meta),
            count
        )),
    }
}

fn export_fushi_archive(
    books_root: &Path,
    destination: &Path,
    include_epubs: bool,
    language: &str,
) -> Result<FushiExportSummary, String> {
    let lang_filter = match language {
        "ja" => "ja",
        "en" => "en",
        _ => "all",
    };
    if !books_root.is_dir() {
        return Err("No books directory found to export.".to_string());
    }
    let books_canon = fs::canonicalize(books_root).map_err(|e| e.to_string())?;
    let temporary =
        destination.with_file_name(format!(".fushi-export-{}.tmp", uuid::Uuid::new_v4().simple()));

    let outcome = (|| -> Result<FushiExportSummary, String> {
        let mut writer = ZipWriter::new(BufWriter::new(
            fs::File::create(&temporary).map_err(|e| e.to_string())?,
        ));
        let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let mut seen: HashSet<String> = HashSet::new();

        // Dotfile marker is skipped by Fushi's Hoshi importer and rejected by Belldandy restore_folder.
        let marker = serde_json::to_vec_pretty(&FushiExportMarker {
            version: 1,
            purpose: "fushi-export".to_string(),
            include_epubs,
            language: lang_filter.to_string(),
        })
        .map_err(|e| e.to_string())?;
        writer
            .start_file(FUSHI_EXPORT_MARKER, deflated)
            .map_err(|e| e.to_string())?;
        writer.write_all(&marker).map_err(|e| e.to_string())?;
        seen.insert(FUSHI_EXPORT_MARKER.to_ascii_lowercase());

        let mut exported_books = 0usize;
        let mut archived_books = 0usize;
        let mut included_epubs = 0usize;
        let mut total_sessions = 0usize;

        let mut entries: Vec<_> = fs::read_dir(books_root)
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .collect();
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let dir = entry.path();
            let folder_name = entry.file_name().to_string_lossy().into_owned();
            if folder_name.starts_with('.') || folder_name == "statistics_archive" {
                continue;
            }
            let Some(dir_canon) = confined_canonical(&books_canon, &dir) else {
                continue;
            };
            if !dir_canon.is_dir() {
                continue;
            }
            let Some(meta) = crate::library::load_metadata_at(&dir_canon) else {
                continue;
            };
            let title = crate::library::display_title(&meta);
            let book_lang =
                crate::report::guess_book_language(&title, meta.book_language.as_deref());
            if lang_filter != "all" && book_lang != lang_filter {
                continue;
            }

            let stats_path = dir_canon.join("statistics.json");
            let raw_stats = match confined_canonical(&dir_canon, &stats_path).filter(|p| p.is_file()) {
                Some(p) => Some(
                    fs::read(&p)
                        .map_err(|e| format!("Failed to read statistics for \"{title}\": {e}"))?,
                ),
                None => None,
            };
            let sessions = match raw_stats.as_deref() {
                Some(bytes) => count_sessions_in_raw_statistics(bytes)
                    .map_err(|e| format!("Invalid statistics for \"{title}\": {e}"))?,
                None => 0,
            };
            let bookmark_path = dir_canon.join(crate::library::BOOKMARK_FILE);
            let has_bookmark = confined_canonical(&dir_canon, &bookmark_path)
                .is_some_and(|p| p.is_file());
            let epub_path = if include_epubs {
                locate_book_epub(&dir_canon, &dir_canon, &meta)?
            } else {
                None
            };

            if sessions == 0 && !has_bookmark && epub_path.is_none() {
                continue;
            }

            let meta_path = dir_canon.join("metadata.json");
            let wrote_meta = write_confined_file(
                &mut writer,
                &books_canon,
                &meta_path,
                &format!("{folder_name}/metadata.json"),
                &mut seen,
                deflated,
            )
            .map_err(|e| e.to_string())?;
            if !wrote_meta {
                continue;
            }

            if let Some(bytes) = raw_stats {
                if let Some(entry_name) = normalize_zip_entry(&format!("{folder_name}/statistics.json"))
                    && seen.insert(entry_name.to_ascii_lowercase())
                {
                    writer
                        .start_file(&entry_name, deflated)
                        .map_err(|e| e.to_string())?;
                    writer.write_all(&bytes).map_err(|e| e.to_string())?;
                }
            }
            if has_bookmark {
                write_confined_file(
                    &mut writer,
                    &books_canon,
                    &bookmark_path,
                    &format!("{folder_name}/bookmark.json"),
                    &mut seen,
                    deflated,
                )
                .map_err(|e| e.to_string())?;
            }
            let bookinfo_path = dir_canon.join(crate::library::BOOKINFO_FILE);
            if bookinfo_path.is_file() {
                write_confined_file(
                    &mut writer,
                    &books_canon,
                    &bookinfo_path,
                    &format!("{folder_name}/bookinfo.json"),
                    &mut seen,
                    deflated,
                )
                .map_err(|e| e.to_string())?;
            }
            if let Some(epub_canon) = epub_path {
                if let Some(file_name) = epub_canon.file_name().map(|n| n.to_string_lossy()) {
                    let added = write_confined_file(
                        &mut writer,
                        &books_canon,
                        &epub_canon,
                        &format!("{folder_name}/{file_name}"),
                        &mut seen,
                        stored,
                    )
                    .map_err(|e| e.to_string())?;
                    if added {
                        included_epubs += 1;
                    }
                }
            }

            exported_books += 1;
            total_sessions += sessions;
        }

        // Include archived statistics for deleted books matching the language filter.
        let archive_dir = books_root.join("statistics_archive");
        if let Some(archive_canon) = confined_canonical(&books_canon, &archive_dir)
            && archive_canon.is_dir()
            && let Ok(read_dir) = fs::read_dir(&archive_canon)
        {
            let mut arch_entries: Vec<_> = read_dir.filter_map(Result::ok).collect();
            arch_entries.sort_by_key(|e| e.file_name());
            for entry in arch_entries {
                let dir = entry.path();
                let folder_name = entry.file_name().to_string_lossy().into_owned();
                if folder_name.starts_with('.') {
                    continue;
                }
                let Some(dir_canon) = confined_canonical(&archive_canon, &dir) else {
                    continue;
                };
                if !dir_canon.is_dir() {
                    continue;
                }
                let Some(meta) = crate::library::load_metadata_at(&dir_canon) else {
                    continue;
                };
                let title = crate::library::display_title(&meta);
                let book_lang =
                    crate::report::guess_book_language(&title, meta.book_language.as_deref());
                if lang_filter != "all" && book_lang != lang_filter {
                    continue;
                }
                let stats_path = dir_canon.join("statistics.json");
                let Some(stats_canon) =
                    confined_canonical(&dir_canon, &stats_path).filter(|p| p.is_file())
                else {
                    continue;
                };
                let bytes = fs::read(&stats_canon)
                    .map_err(|e| format!("Failed to read archived statistics for \"{title}\": {e}"))?;
                let sessions = count_sessions_in_raw_statistics(&bytes)
                    .map_err(|e| format!("Invalid archived statistics for \"{title}\": {e}"))?;
                if sessions == 0 {
                    continue;
                }
                let meta_path = dir_canon.join("metadata.json");
                let wrote_meta = write_confined_file(
                    &mut writer,
                    &books_canon,
                    &meta_path,
                    &format!("statistics_archive/{folder_name}/metadata.json"),
                    &mut seen,
                    deflated,
                )
                .map_err(|e| e.to_string())?;
                if !wrote_meta {
                    continue;
                }
                if let Some(entry_name) =
                    normalize_zip_entry(&format!("statistics_archive/{folder_name}/statistics.json"))
                    && seen.insert(entry_name.to_ascii_lowercase())
                {
                    writer
                        .start_file(&entry_name, deflated)
                        .map_err(|e| e.to_string())?;
                    writer.write_all(&bytes).map_err(|e| e.to_string())?;
                }
                archived_books += 1;
                total_sessions += sessions;
            }
        }

        if exported_books == 0 && archived_books == 0 {
            return Err("No matching reading records found to export.".to_string());
        }

        writer
            .finish()
            .map_err(|e| e.to_string())?
            .into_inner()
            .map_err(|e| e.to_string())?
            .sync_all()
            .map_err(|e| e.to_string())?;
        crate::library::rename_retrying(&temporary, destination).map_err(|e| e.to_string())?;
        let archive_bytes = fs::metadata(destination).map(|m| m.len()).unwrap_or(0);
        Ok(FushiExportSummary {
            exported_books,
            archived_books,
            included_epubs,
            total_sessions,
            archive_bytes,
            language: lang_filter.to_string(),
        })
    })();

    if outcome.is_err() {
        fs::remove_file(&temporary).ok();
    }
    outcome
}

#[tauri::command(async)]
pub fn export_fushi_books_backup(
    app: AppHandle,
    destination: String,
    include_epubs: bool,
    language: Option<String>,
) -> Result<FushiExportSummary, String> {
    crate::sync::storage::wait_for_writes();
    let root = crate::library::books_dir(&app);
    export_fushi_archive(
        &root,
        Path::new(&destination),
        include_epubs,
        language.as_deref().unwrap_or("all"),
    )
}

#[tauri::command(async)]
pub fn backup_folder(app: AppHandle, folder: String, destination: String) -> Result<(), String> {
    let root = storage_dir(&app, &folder)?;
    if folder == "Books" {
        crate::sync::storage::wait_for_writes();
    }
    let profiles_root = app.state::<Profiles>().root.clone();
    archive_directory(&root, &folder, Some(&profiles_root), Path::new(&destination))
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn restore_folder(
    app: AppHandle,
    state: State<'_, LookupState>,
    folder: String,
    path: String,
) -> Result<(), String> {
    let destination = storage_dir(&app, &folder)?;
    if folder == "Books" {
        crate::sync::gdrive::manager::stop().await;
        crate::sync::storage::wait_for_writes();
    }
    let profiles_root = app.state::<Profiles>().root.clone();
    {
        let _engine = (folder == "Dictionaries").then(|| state.lock_for_update());
        restore_archive(Path::new(&path), &destination, &folder, Some(&profiles_root))
            .map_err(|error| error.to_string())?;
    }
    if folder == "Books" {
        crate::sync::gdrive::manager::reset_connection(true).map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_validates_folder_type_and_preserves_english_dict_profile() {
        let dir = std::env::temp_dir().join(format!("belldandy-backup-{}", uuid::Uuid::new_v4()));
        let dicts = dir.join("Dictionaries");
        let books = dir.join("Books");
        fs::create_dir_all(dicts.join("term/OALD")).unwrap();
        fs::write(dicts.join("config.json"), b"{}").unwrap();
        fs::write(dicts.join("term/OALD/index.json"), b"{\"title\":\"OALD\"}").unwrap();
        let en_dir = Profile::En.dict_dir(&dir);
        fs::create_dir_all(&en_dir).unwrap();
        fs::write(en_dir.join("dict_config.json"), b"{\"termDictionaries\":[{\"fileName\":\"OALD\",\"isEnabled\":true,\"order\":0,\"category\":\"none\"}]}").unwrap();
        fs::write(en_dir.join("collapsed.json"), b"[\"OALD\"]").unwrap();
        fs::create_dir_all(books.join("Sample")).unwrap();
        fs::write(books.join("Sample/metadata.json"), b"{}").unwrap();

        let archive = dir.join("dicts.hoshi");
        archive_directory(&dicts, "Dictionaries", Some(&dir), &archive).unwrap();

        // Wrong target folder must be rejected without touching Books.
        let err = restore_archive(&archive, &books, "Books", Some(&dir)).unwrap_err();
        assert!(err.to_string().contains("Dictionaries"), "unexpected error: {err}");
        assert!(books.join("Sample/metadata.json").is_file());

        // Restore into a fresh root must recover both Dictionaries and Profiles/en dict configs.
        let fresh = dir.join("fresh");
        fs::create_dir_all(&fresh).unwrap();
        let fresh_dicts = fresh.join("Dictionaries");
        restore_archive(&archive, &fresh_dicts, "Dictionaries", Some(&fresh)).unwrap();
        assert!(fresh_dicts.join("term/OALD/index.json").is_file());
        assert!(!fresh_dicts.join(MANIFEST_FILE).exists());
        assert!(!fresh_dicts.join(PROFILES_BACKUP_DIR).exists());
        assert!(Profile::En.dict_dir(&fresh).join("dict_config.json").is_file());
        assert_eq!(
            fs::read_to_string(Profile::En.dict_dir(&fresh).join("collapsed.json")).unwrap(),
            "[\"OALD\"]"
        );

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn backup_rejects_unrecognized_non_empty_archive() {
        let dir = std::env::temp_dir().join(format!("belldandy-badbak-{}", uuid::Uuid::new_v4()));
        let junk = dir.join("junk");
        let books = dir.join("Books");
        fs::create_dir_all(&junk).unwrap();
        fs::write(junk.join("random.txt"), b"not a backup").unwrap();
        fs::create_dir_all(books.join("KeepMe")).unwrap();
        fs::write(books.join("KeepMe/metadata.json"), b"{}").unwrap();

        let archive = dir.join("random.hoshi");
        {
            let file = fs::File::create(&archive).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file("random.txt", zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, b"not a backup").unwrap();
            zip.finish().unwrap();
        }
        let err = restore_archive(&archive, &books, "Books", Some(&dir)).unwrap_err();
        assert!(err.to_string().contains("Unrecognized backup archive"), "unexpected error: {err}");
        assert!(books.join("KeepMe/metadata.json").is_file());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn backup_rejects_empty_manifest_only_archive_and_clears_stale_en_profile_on_legacy_restore() {
        let dir = std::env::temp_dir().join(format!("belldandy-emptybak-{}", uuid::Uuid::new_v4()));
        let books = dir.join("Books");
        fs::create_dir_all(books.join("KeepBook")).unwrap();
        fs::write(books.join("KeepBook/metadata.json"), b"{}").unwrap();

        // Manifest-only empty archive must NOT wipe Books.
        let empty_archive = dir.join("empty-manifest.hoshi");
        {
            let file = fs::File::create(&empty_archive).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file(MANIFEST_FILE, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, br#"{"version":1,"folder":"Books"}"#).unwrap();
            zip.finish().unwrap();
        }
        let err = restore_archive(&empty_archive, &books, "Books", Some(&dir)).unwrap_err();
        assert!(err.to_string().contains("empty"), "unexpected error: {err}");
        assert!(books.join("KeepBook/metadata.json").is_file());

        // Fresh-install empty library backup (manifest + empty .sync.json + empty statistics_archive/)
        // must ALSO be rejected so it cannot wipe an existing non-empty Books library.
        let fresh_empty = dir.join("fresh-empty.hoshi");
        {
            let file = fs::File::create(&fresh_empty).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file(MANIFEST_FILE, zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, br#"{"version":1,"folder":"Books"}"#).unwrap();
            zip.start_file(".sync.json", zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, br#"{"books":{},"shelvesPending":false}"#).unwrap();
            zip.add_directory("statistics_archive", zip::write::SimpleFileOptions::default()).unwrap();
            zip.finish().unwrap();
        }
        let err = restore_archive(&fresh_empty, &books, "Books", Some(&dir)).unwrap_err();
        assert!(err.to_string().contains("Invalid backup archive"), "unexpected error: {err}");
        assert!(books.join("KeepBook/metadata.json").is_file());

        // Legacy shelves-only Books backup (shelves.json with actual shelves) must be accepted.
        let shelves_archive = dir.join("legacy-shelves.hoshi");
        {
            let file = fs::File::create(&shelves_archive).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file("shelves.json", zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, br#"{"Favorites":{"modified":1,"value":0}}"#).unwrap();
            zip.finish().unwrap();
        }
        let books2 = dir.join("Books2");
        restore_archive(&shelves_archive, &books2, "Books", Some(&dir)).unwrap();
        assert!(books2.join("shelves.json").is_file());

        // Legacy Dictionaries archive (Title-case Term/ without .belldandy-profiles) clears stale EN dict configs.
        let en_dir = Profile::En.dict_dir(&dir);
        fs::create_dir_all(&en_dir).unwrap();
        fs::write(en_dir.join("dict_config.json"), b"{\"termDictionaries\":[{\"fileName\":\"Stale\"}]}").unwrap();
        fs::write(en_dir.join("collapsed.json"), b"[\"Stale\"]").unwrap();
        let legacy_dicts = dir.join("legacy-dicts.hoshi");
        {
            let file = fs::File::create(&legacy_dicts).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.add_directory("Term/JMdict", zip::write::SimpleFileOptions::default()).unwrap();
            zip.start_file("Term/JMdict/index.json", zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut zip, br#"{"title":"JMdict"}"#).unwrap();
            zip.finish().unwrap();
        }
        let dicts = dir.join("Dictionaries");
        restore_archive(&legacy_dicts, &dicts, "Dictionaries", Some(&dir)).unwrap();
        assert!(dicts.join("Term/JMdict/index.json").is_file());
        assert!(!en_dir.join("dict_config.json").exists());
        assert!(!en_dir.join("collapsed.json").exists());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn fushi_export_filters_language_preserves_session_ids_and_is_rejected_by_desktop_restore() {
        let dir = std::env::temp_dir().join(format!("belldandy-fushi-exp-{}", uuid::Uuid::new_v4()));
        let books = dir.join("Books");
        let ja_book = books.join("無職転生");
        let en_book = books.join("Harry Potter");
        let arch_ja = books.join("statistics_archive/ArchivedJA");
        fs::create_dir_all(&ja_book).unwrap();
        fs::create_dir_all(&en_book).unwrap();
        fs::create_dir_all(&arch_ja).unwrap();

        fs::write(
            ja_book.join("metadata.json"),
            r#"{"id":"JA1","title":"無職転生","folder":"無職転生","bookLanguage":"ja","epub":"mushoku.epub"}"#.as_bytes(),
        )
        .unwrap();
        let raw_ja_stats = br#"{"sess-keep-id-001":{"modified":100,"value":{"startedAt":1700000000000,"readingTime":600.0,"charactersRead":3200}}}"#;
        fs::write(ja_book.join("statistics.json"), raw_ja_stats).unwrap();
        fs::write(
            ja_book.join("bookmark.json"),
            br#"{"chapterIndex":1,"progress":0.4,"characterCount":3200}"#,
        )
        .unwrap();
        fs::write(
            ja_book.join("bookinfo.json"),
            br#"{"version":2,"characterCount":100000,"chapterInfo":{}}"#,
        )
        .unwrap();
        fs::write(ja_book.join("mushoku.epub"), b"FAKE-EPUB-BYTES").unwrap();
        fs::write(ja_book.join("cover.jpg"), b"FAKE-COVER").unwrap();
        fs::write(ja_book.join("sasayaki_transcript.json"), b"FAKE-TRANSCRIPT").unwrap();

        fs::write(
            en_book.join("metadata.json"),
            br#"{"id":"EN1","title":"Harry Potter","folder":"Harry Potter","bookLanguage":"en","epub":"hp.epub"}"#,
        )
        .unwrap();
        fs::write(
            en_book.join("statistics.json"),
            br#"{"sess-en-001":{"modified":200,"value":{"startedAt":1700005000000,"readingTime":900.0,"charactersRead":5400}}}"#,
        )
        .unwrap();
        fs::write(en_book.join("hp.epub"), b"FAKE-HP-EPUB").unwrap();

        fs::write(
            arch_ja.join("metadata.json"),
            r#"{"id":"ARCH1","title":"古い小説","folder":"ArchivedJA","bookLanguage":"ja"}"#.as_bytes(),
        )
        .unwrap();
        fs::write(
            arch_ja.join("statistics.json"),
            br#"{"sess-arch-001":{"modified":50,"value":{"startedAt":1690000000000,"readingTime":300.0,"charactersRead":1500}}}"#,
        )
        .unwrap();

        // 1. Lightweight JA-only export (no EPUBs, no covers, no sasayaki files).
        let ja_out = dir.join("Fushi_JA_Light.hoshi");
        let summary = export_fushi_archive(&books, &ja_out, false, "ja").unwrap();
        assert_eq!(summary.exported_books, 1);
        assert_eq!(summary.archived_books, 1);
        assert_eq!(summary.included_epubs, 0);
        assert_eq!(summary.total_sessions, 2);

        let mut zip = ZipArchive::new(fs::File::open(&ja_out).unwrap()).unwrap();
        let names: Vec<String> = (0..zip.len())
            .map(|i| zip.by_index(i).unwrap().name().unwrap().to_string())
            .collect();
        assert!(names.contains(&FUSHI_EXPORT_MARKER.to_string()));
        assert!(names.contains(&"無職転生/metadata.json".to_string()));
        assert!(names.contains(&"無職転生/statistics.json".to_string()));
        assert!(names.contains(&"無職転生/bookmark.json".to_string()));
        assert!(names.contains(&"無職転生/bookinfo.json".to_string()));
        assert!(names.contains(&"statistics_archive/ArchivedJA/statistics.json".to_string()));
        assert!(!names.iter().any(|n| n.contains("Harry Potter")));
        assert!(!names.iter().any(|n| n.ends_with(".epub")));
        assert!(!names.iter().any(|n| n.contains("cover.jpg")));
        assert!(!names.iter().any(|n| n.contains("sasayaki_")));

        // Raw statistics.json bytes (and original session IDs) are preserved byte-for-byte.
        let mut extracted_stats = Vec::new();
        std::io::Read::read_to_end(
            &mut zip.by_name("無職転生/statistics.json").unwrap(),
            &mut extracted_stats,
        )
        .unwrap();
        assert_eq!(extracted_stats, raw_ja_stats);
        drop(zip);

        // 2. Desktop restore_archive MUST reject the Fushi export archive without touching Books!
        let err = restore_archive(&ja_out, &books, "Books", Some(&dir)).unwrap_err();
        assert!(
            err.to_string().contains("Fushi"),
            "unexpected restore rejection error: {err}"
        );
        assert!(en_book.join("hp.epub").is_file(), "Books must stay intact");

        // 3. Full EN-only export with EPUB included.
        let en_out = dir.join("Fushi_EN_Full.hoshi");
        let en_summary = export_fushi_archive(&books, &en_out, true, "en").unwrap();
        assert_eq!(en_summary.exported_books, 1);
        assert_eq!(en_summary.archived_books, 0);
        assert_eq!(en_summary.included_epubs, 1);
        let zip_en = ZipArchive::new(fs::File::open(&en_out).unwrap()).unwrap();
        let en_names: Vec<String> = (0..zip_en.len())
            .map(|i| zip_en.name_for_index(i).unwrap().unwrap().to_string())
            .collect();
        assert!(en_names.contains(&"Harry Potter/hp.epub".to_string()));
        assert!(!en_names.iter().any(|n| n.contains("無職転生")));

        // 4. Legacy daily-array statistics format is recognized and exported verbatim;
        //    epubRemoved=true never includes stray EPUBs.
        let legacy_book = books.join("LegacyBook");
        fs::create_dir_all(&legacy_book).unwrap();
        fs::write(
            legacy_book.join("metadata.json"),
            br#"{"id":"LEG1","title":"Legacy Novel","folder":"LegacyBook","bookLanguage":"en","epubRemoved":true}"#,
        )
        .unwrap();
        fs::write(
            legacy_book.join("statistics.json"),
            br#"[{"dateKey":"2026-01-02","charactersRead":2500,"readingTime":400.0}]"#,
        )
        .unwrap();
        fs::write(legacy_book.join("stray.epub"), b"SHOULD-NOT-EXPORT").unwrap();
        let leg_out = dir.join("Fushi_Legacy.hoshi");
        let leg_summary = export_fushi_archive(&books, &leg_out, true, "en").unwrap();
        assert_eq!(leg_summary.exported_books, 2);
        assert_eq!(leg_summary.included_epubs, 1); // Only Harry Potter's EPUB, NOT stray.epub
        assert_eq!(leg_summary.total_sessions, 2);

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    #[ignore = "reads real local Belldandy Books folder and tests Fushi export into temp zip"]
    fn live_desktop_books_fushi_export_smoke() {
        let appdata = PathBuf::from(std::env::var("APPDATA").expect("APPDATA"));
        let books = crate::migration::live_data_dir(&appdata).join("Books");
        assert!(books.is_dir(), "missing local Belldandy Books dir");
        let tmp_out = std::env::temp_dir().join(format!(
            "Fushi_Belldandy_Smoke_{}.hoshi",
            uuid::Uuid::new_v4()
        ));
        let summary = export_fushi_archive(&books, &tmp_out, false, "all")
            .expect("live lightweight Fushi export failed");
        eprintln!(
            "LIVE FUSHI EXPORT SMOKE: books={} archived={} epubs={} sessions={} bytes={}",
            summary.exported_books,
            summary.archived_books,
            summary.included_epubs,
            summary.total_sessions,
            summary.archive_bytes,
        );
        // Verify desktop restore rejects it
        let dummy_target = std::env::temp_dir().join(format!("dummy-books-{}", uuid::Uuid::new_v4()));
        assert!(restore_archive(&tmp_out, &dummy_target, "Books", None).is_err());
        fs::remove_file(&tmp_out).ok();
        fs::remove_dir_all(&dummy_target).ok();
    }
}
