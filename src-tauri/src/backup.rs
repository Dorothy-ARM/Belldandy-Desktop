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
const PROFILES_BACKUP_DIR: &str = ".belldandy-profiles";
const EN_DICT_FILES: &[&str] = &["dict_config.json", "collapsed.json"];

#[derive(Serialize, Deserialize)]
struct BackupManifest {
    version: u32,
    folder: String,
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

fn looks_like_dictionaries(restored: &Path) -> bool {
    if restored.join("config.json").is_file() || restored.join("collapsed.json").is_file() {
        return true;
    }
    ["term", "frequency", "pitch", "kanji"]
        .iter()
        .any(|dir| restored.join(dir).is_dir())
}

fn looks_like_books(restored: &Path) -> bool {
    if restored.join(".shelves.json").is_file()
        || restored.join(".series.json").is_file()
        || restored.join(".sync.json").is_file()
        || restored.join("statistics_archive").is_dir()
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
    let manifest_path = restored.join(MANIFEST_FILE);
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
        return Ok(());
    }

    let is_dict = looks_like_dictionaries(restored);
    let is_books = looks_like_books(restored);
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

fn restore_profile_dict_configs(restored: &Path, profiles_root: &Path) -> Fallible {
    let backup_en = restored.join(PROFILES_BACKUP_DIR).join("en");
    if backup_en.is_dir() {
        let target_en = Profile::En.dict_dir(profiles_root);
        fs::create_dir_all(&target_en)?;
        for file in EN_DICT_FILES {
            let src = backup_en.join(file);
            if src.is_file() {
                let dst = target_en.join(file);
                let tmp = target_en.join(format!(".{file}.tmp"));
                fs::copy(&src, &tmp)?;
                crate::library::rename_retrying(&tmp, &dst)?;
            }
        }
    }
    let backup_profiles = restored.join(PROFILES_BACKUP_DIR);
    if backup_profiles.exists() {
        fs::remove_dir_all(&backup_profiles).ok();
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
    let result = (|| -> Fallible {
        fs::create_dir(&restored)?;
        ZipArchive::new(fs::File::open(archive_path)?)?.extract(&restored)?;
        validate_restored_folder(&restored, folder)?;
        let staged_profiles = restored.join(PROFILES_BACKUP_DIR);
        let moved_profiles = if staged_profiles.exists() {
            let target = staging.join(PROFILES_BACKUP_DIR);
            fs::rename(&staged_profiles, &target)?;
            Some(target)
        } else {
            None
        };
        if destination.exists() {
            fs::rename(destination, &previous)?;
        }
        if let Err(error) = fs::rename(&restored, destination) {
            if previous.exists() {
                fs::rename(&previous, destination).map_err(|rollback| {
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
            && moved_profiles.is_some()
        {
            restore_profile_dict_configs(&staging, profiles_root)?;
        }
        Ok(())
    })();
    if result.is_ok() || !previous.exists() {
        fs::remove_dir_all(&staging).ok();
    }
    result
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
}
