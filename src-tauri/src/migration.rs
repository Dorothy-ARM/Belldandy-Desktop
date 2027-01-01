use std::fs;
use std::io;
use std::path::Path;

const CURRENT: &str = "misaka.dorothy1210.belldandy";
const LEGACY: &str = "moe.dorothy1210.belldandy";
const MARKER: &str = ".migrated-from-moe";
const USER_DATA: &[&str] = &[
    "Profiles", "Books", "Dictionaries", "Fonts", "anki_config.json",
    "Verdandi", "Nakuru", "drive-sync.json",
];

#[cfg(test)]
pub(crate) fn live_data_dir(parent: &Path) -> std::path::PathBuf {
    let current = parent.join(CURRENT);
    if current.is_dir() { current } else { parent.join(LEGACY) }
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes junctions, which are not necessarily reported as symlinks.
        meta.file_attributes() & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

// Inspect the entry itself, including broken links, without following it.
fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn can_migrate(target: &Path) -> io::Result<bool> {
    let Some(meta) = metadata(target)? else {
        return Ok(true);
    };
    if !meta.is_dir() || is_link(&meta) || metadata(&target.join(MARKER))?.is_some() {
        return Ok(false);
    }
    for name in USER_DATA {
        if metadata(&target.join(name))?.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn migrate(target: &Path) -> io::Result<()> {
    if target.file_name() != Some(CURRENT.as_ref()) || !can_migrate(target)? {
        return Ok(());
    }
    let Some(parent) = target.parent() else { return Ok(()) };
    let legacy = parent.join(LEGACY);
    let Some(meta) = metadata(&legacy)? else { return Ok(()) };
    if !meta.is_dir() || is_link(&meta) {
        return Ok(());
    }

    // Stage on the same volume. A failed read or full disk must not leave a
    // half-copied Books/Profiles tree that would block a later migration.
    let stage = tempfile::tempdir_in(parent)?;
    copy_tree(&legacy, stage.path())?;
    if !can_migrate(target)? {
        return Ok(());
    }
    if metadata(target)?.is_none() {
        fs::File::create_new(stage.path().join(MARKER))?;
        return fs::rename(stage.path(), target);
    }
    merge_staged(stage.path(), target)?;
    fs::File::create_new(target.join(MARKER))?;
    Ok(())
}

fn copy_tree(source: &Path, stage: &Path) -> io::Result<()> {
    for item in fs::read_dir(source)? {
        let item = item?;
        let path = item.path();
        let dest = stage.join(item.file_name());
        let meta = path.symlink_metadata()?;
        if is_link(&meta) || (!meta.is_file() && !meta.is_dir()) {
            eprintln!("Skipping link or special file during migration: {}", path.display());
            continue;
        }
        if meta.is_dir() {
            fs::create_dir(&dest)?;
            copy_tree(&path, &dest)?;
        } else {
            let bytes = fs::copy(&path, dest)?;
            if bytes != meta.len() || path.metadata()?.modified()? != meta.modified()? {
                return Err(io::Error::other(format!("Changed during copy: {}", path.display())));
            }
        }
    }
    Ok(())
}

// Only move staged copies. Preserve incidental files such as window state
// that may already have been created in the otherwise unused destination.
fn merge_staged(stage: &Path, target: &Path) -> io::Result<()> {
    for item in fs::read_dir(stage)? {
        let item = item?;
        let dest = target.join(item.file_name());
        let directory = item.file_type()?.is_dir();
        if let Some(meta) = metadata(&dest)? {
            if directory && meta.is_dir() && !is_link(&meta) {
                merge_staged(&item.path(), &dest)?;
            }
        } else if directory {
            fs::rename(item.path(), dest)?;
        } else {
            tempfile::TempPath::try_from_path(item.path())?.persist_noclobber(dest)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_the_whole_tree_and_keeps_legacy_independent() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join(LEGACY);
        let new = root.path().join(CURRENT);
        fs::create_dir_all(old.join("Books/日本語/empty")).unwrap();
        let files = ["Books/日本語/book.epub", "Profiles/en/anki_config.json", "Dictionaries/config.json",
                     "Fonts/font.ttf", "Nakuru/runtime", "Verdandi/model", "anki_config.json",
                     ".window-state.json", "other/nested/file"];
        for file in files {
            let path = old.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, file).unwrap();
        }
        assert_eq!(live_data_dir(root.path()), old);
        fs::create_dir(&new).unwrap();
        migrate(&new).unwrap();
        assert_eq!(live_data_dir(root.path()), new);
        assert!(new.join(MARKER).is_file());
        assert!(new.join("Books/日本語/empty").is_dir());
        for file in files {
            assert_eq!(fs::read_to_string(new.join(file)).unwrap(), file);
            fs::write(new.join(file), "changed").unwrap();
            assert_eq!(fs::read_to_string(old.join(file)).unwrap(), file);
        }
    }

    #[test]
    fn skips_links_in_both_trees_without_skipping_regular_files() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join(LEGACY);
        let new = root.path().join(CURRENT);
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::create_dir_all(old.join("dest-link")).unwrap();
        fs::create_dir(&new).unwrap();
        fs::write(old.join("dest-link/file"), "keep inside").unwrap();
        fs::write(old.join("regular"), "copy").unwrap();
        for link in [old.join("source-link"), new.join("dest-link")] {
            #[cfg(unix)]
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            // Junctions work without Developer Mode or elevated symlink privileges.
            #[cfg(windows)]
            assert!(std::process::Command::new("cmd")
                .current_dir(root.path())
                .args(["/d", "/c", "mklink", "/J"])
                .arg(link.strip_prefix(root.path()).unwrap())
                .arg("outside")
                .output().unwrap().status.success());
        }
        migrate(&new).unwrap();
        assert!(new.join(MARKER).is_file());
        assert!(new.join("regular").is_file());
        assert!(metadata(&new.join("source-link")).unwrap().is_none());
        assert!(!outside.join("file").exists());
    }

    #[test]
    fn leaves_existing_user_data_untouched() {
        for name in USER_DATA {
            let root = tempfile::tempdir().unwrap();
            let old = root.path().join(LEGACY);
            let new = root.path().join(CURRENT);
            fs::create_dir(&old).unwrap();
            fs::write(old.join("old"), "old").unwrap();
            fs::create_dir(&new).unwrap();
            if name.ends_with(".json") {
                fs::write(new.join(name), "existing").unwrap();
            } else {
                fs::create_dir(new.join(name)).unwrap();
            }
            migrate(&new).unwrap();
            assert_eq!(fs::read_dir(&new).unwrap().count(), 1);
            assert!(new.join(name).exists());
        }
    }

    #[test]
    fn marker_alone_prevents_reimport_and_existing_files_win() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join(LEGACY);
        let new = root.path().join(CURRENT);
        for dir in [&old, &new] {
            fs::create_dir_all(dir.join("extra")).unwrap();
        }
        fs::write(old.join("extra/keep"), "old").unwrap();
        fs::write(new.join("extra/keep"), "new").unwrap();
        fs::write(old.join("extra/copy"), "copied").unwrap();
        migrate(&new).unwrap();
        assert_eq!(fs::read_to_string(new.join("extra/keep")).unwrap(), "new");
        assert!(new.join("extra/copy").is_file());
        fs::write(old.join("later"), "later").unwrap();
        migrate(&new).unwrap();
        assert!(!new.join("later").exists());
    }

    #[test]
    fn missing_target_is_published_only_when_legacy_exists() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join(LEGACY);
        let new = root.path().join(CURRENT);
        migrate(&new).unwrap();
        assert!(!new.exists());
        fs::create_dir_all(old.join("Books")).unwrap();
        migrate(&new).unwrap();
        assert!(new.join("Books").is_dir());
        assert!(new.join(MARKER).is_file());
    }
}
