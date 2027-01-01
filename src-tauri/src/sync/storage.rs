use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::Emitter;
use unicode_normalization::UnicodeNormalization;

use crate::highlights::{self, HighlightRecords};
use crate::library::{self, BookMetadata, Bookmark, DISTANT_PAST};
use crate::sasayaki::{self, SasayakiMatchData};
use crate::statistics::{self, Sessions};
use crate::sync::app;
use crate::sync::model::{
    SyncBook, SyncBookmark, SyncFileType, SyncFiles, SyncHighlight, SyncMetadata, SyncPlayback,
    SyncResult, SyncShelves, Timestamped,
};

pub const SASAYAKI_MATCH: &str = "sasayaki_match.json";
pub const SASAYAKI_TRANSCRIPT: &str = "sasayaki_transcript.json";
const HIGHLIGHTS: &str = "highlights.json";
const STATISTICS: &str = "statistics.json";
const STATISTICS_ARCHIVE: &str = "statistics_archive";
pub const BOOKS_CHANGED: &str = "sync://books-changed";

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SyncRecord {
    pub generation: i64,
    pub deleted: bool,
    pub files: SyncFiles,
    pub sources: HashMap<SyncFileType, i64>,
    pub attached: bool,
    pub pending: bool,
    pub cleanup: HashSet<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub epub_conflict: bool,
}

impl SyncRecord {
    pub fn needs_upload(&self, kind: SyncFileType) -> bool {
        self.attached
            && (!self.deleted || kind == SyncFileType::Cover)
            && self.sources.get(&kind).is_some_and(|&source| {
                self.files
                    .get(&kind)
                    .is_none_or(|file| file.modified < source)
            })
    }

    pub fn needs_download(&self, kind: SyncFileType) -> bool {
        if kind == SyncFileType::Epub && self.epub_conflict {
            return false;
        }
        (!self.deleted || kind == SyncFileType::Cover)
            && self.files.get(&kind).is_some_and(|file| {
                self.sources
                    .get(&kind)
                    .is_none_or(|&source| source < file.modified)
            })
    }

    pub fn can_apply_download(&self, original: &Self, kind: SyncFileType) -> bool {
        self.generation == original.generation
            && self.deleted == original.deleted
            && self.files.get(&kind) == original.files.get(&kind)
            && self.needs_download(kind)
    }

    pub fn can_publish(&self, kind: SyncFileType, source: i64, generation: i64) -> bool {
        self.generation == generation
            && self.sources.get(&kind) == Some(&source)
            && (!self.deleted || kind == SyncFileType::Cover)
            && self
                .files
                .get(&kind)
                .is_none_or(|file| file.modified <= source)
    }

    pub fn new(generation: i64, deleted: bool) -> Self {
        SyncRecord {
            generation,
            deleted,
            files: HashMap::new(),
            sources: HashMap::new(),
            attached: false,
            pending: true,
            cleanup: HashSet::new(),
            epub_conflict: false,
        }
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SyncState {
    pub books: HashMap<String, SyncRecord>,
    pub shelves_pending: bool,
}

#[derive(Default)]
pub struct SyncStorage {
    state: SyncState,
}

static SHARED: LazyLock<Mutex<SyncStorage>> = LazyLock::new(Mutex::default);

pub fn shared() -> MutexGuard<'static, SyncStorage> {
    SHARED.lock().unwrap()
}

type Write = Box<dyn FnOnce() + Send>;
static WRITES: LazyLock<std::sync::mpsc::Sender<Write>> = LazyLock::new(|| {
    let (sender, receiver) = std::sync::mpsc::channel::<Write>();
    std::thread::spawn(move || {
        for write in receiver {
            write();
        }
    });
    sender
});

pub fn wait_for_writes() {
    let (tx, rx) = std::sync::mpsc::channel();
    WRITES
        .send(Box::new(move || {
            let _ = tx.send(());
        }))
        .unwrap();
    rx.recv().unwrap();
}

pub fn queue_write(
    path: PathBuf,
    encode: impl FnOnce() -> SyncResult<Vec<u8>> + Send + 'static,
) -> SyncResult<()> {
    WRITES
        .send(Box::new(move || {
            if let Err(error) = encode().and_then(|bytes| write_atomic(&path, &bytes)) {
                eprintln!("Failed to save {}: {error}", path.display());
            }
        }))
        .map_err(|error| error.to_string().into())
}

pub fn save_json<T: Serialize + Send + 'static>(path: PathBuf, value: T) -> SyncResult<()> {
    queue_write(path, move || Ok(serde_json::to_vec(&value)?))
}

/// Queue a JSON write in FIFO order and wait until the atomic disk write actually finishes,
/// propagating any serialization or I/O failure to the caller before destructive cleanup.
pub fn save_json_sync<T: Serialize + Send + 'static>(path: PathBuf, value: T) -> SyncResult<()> {
    let bytes = serde_json::to_vec(&value)?;
    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
    WRITES
        .send(Box::new(move || {
            let res = write_atomic(&path, &bytes).map_err(|e| e.to_string());
            let _ = tx.send(res);
        }))
        .map_err(|error| error.to_string())?;
    match rx.recv() {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(error.into()),
        Err(error) => Err(error.to_string().into()),
    }
}

pub fn write_atomic(path: &Path, data: &[u8]) -> SyncResult<()> {
    let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4().simple()));
    fs::write(&temporary, data)?;
    if let Err(error) = library::rename_retrying(&temporary, path) {
        fs::remove_file(&temporary).ok();
        return Err(error.into());
    }
    Ok(())
}

pub fn post_books_changed() {
    app().emit(BOOKS_CHANGED, ()).ok();
}

impl SyncStorage {
    pub fn state(&self) -> &SyncState {
        &self.state
    }

    pub fn clear_pending(&mut self, key: &str) -> SyncResult<()> {
        let Some(record) = self.state.books.get_mut(key) else {
            return Ok(());
        };
        record.pending = false;
        self.save()
    }

    pub fn stop_syncing(&mut self, key: &str) -> SyncResult<()> {
        if let Some(record) = self.state.books.get_mut(key) {
            record.pending = false;
            record.cleanup.clear();
            self.save()?;
        }
        Ok(())
    }

    pub fn finish_cleanup(&mut self, key: &str, generation: i64) -> SyncResult<()> {
        let Some(record) = self.state.books.get_mut(key) else {
            return Ok(());
        };
        record.cleanup.remove(&generation);
        self.save()
    }

    pub fn set_shelves_pending(&mut self, pending: bool) -> SyncResult<()> {
        self.state.shelves_pending = pending;
        self.save()
    }

    pub fn publish_file(
        &mut self,
        key: &str,
        file_type: SyncFileType,
        name: Option<String>,
        modified: i64,
        generation: i64,
    ) -> SyncResult<bool> {
        let Some(record) = self.state.books.get_mut(key) else {
            return Ok(false);
        };
        if !record.can_publish(file_type, modified, generation) {
            return Ok(false);
        }
        if name.is_some()
            && record
                .files
                .get(&file_type)
                .is_some_and(|file| file.value.is_some() && file.value != name)
        {
            record.cleanup.insert(generation);
        }
        record.files.insert(
            file_type,
            Timestamped {
                modified,
                value: name,
            },
        );
        record.pending = true;
        self.save_changes(false)?;
        Ok(true)
    }

    pub fn clear_library(&mut self) -> SyncResult<()> {
        for book in library::load_all_books(app()) {
            let key: String = book.folder.nfc().collect();
            app()
                .emit("sync://book-replaced", json!({ "key": key }))
                .ok();
        }
        let books = library::books_dir(app());
        wait_for_writes();
        std::fs::remove_dir_all(&books)?;
        std::fs::create_dir_all(&books)?;
        self.reload();
        post_books_changed();
        Ok(())
    }

    pub fn remove_placeholders(&mut self) -> SyncResult<()> {
        self.remove_placeholders_inner(false)
    }

    /// Remove only purely cached cloud placeholders that have NO unsynced local edits,
    /// preserving any book with pending local changes (renames, shelves, bookmarks, highlights,
    /// sessions, or completion status) when switching OAuth credentials.
    pub fn remove_clean_placeholders(&mut self) -> SyncResult<()> {
        self.remove_placeholders_inner(true)
    }

    fn remove_placeholders_inner(&mut self, preserve_local_edits: bool) -> SyncResult<()> {
        for book in library::load_all_books(app()) {
            if book.epub.is_some() || self.is_epub_removed(&book.folder) {
                continue;
            }
            let root = SyncStorage::book_directory(&book.folder, false);
            let sessions = match statistics::load_checked(&root) {
                Ok(sessions) => sessions,
                Err(error) => {
                    eprintln!(
                        "Skipping placeholder removal at {} due to statistics read error: {error}",
                        root.display()
                    );
                    continue;
                }
            };
            let has_sessions = sessions
                .as_ref()
                .is_some_and(|s| s.values().any(|change| change.value.is_some()));
            let has_completed = book
                .completed
                .as_ref()
                .and_then(|c| c.value)
                .is_some();
            if preserve_local_edits {
                let key: String = book.folder.nfc().collect();
                let is_pending = self
                    .state
                    .books
                    .get(&key)
                    .is_some_and(|record| record.pending);
                let has_bookmark = library::load_bookmark_at(&root).is_some();
                let has_highlights = highlights::load_highlight_records(&root)
                    .values()
                    .any(|change| change.value.is_some());
                if !is_clean_placeholder(
                    &book,
                    is_pending,
                    has_sessions,
                    has_completed,
                    has_bookmark,
                    has_highlights,
                ) {
                    continue;
                }
            }
            if has_sessions || has_completed {
                statistics::archive(app(), &book)?;
            } else {
                let key: String = book.folder.nfc().collect();
                self.state.books.remove(&key);
            }
            library::delete(&root)?;
        }

        post_books_changed();
        Ok(())
    }

    pub fn apply_downloaded_file(
        &mut self,
        key: &str,
        file_type: SyncFileType,
        path: Option<&str>,
        reference: &Timestamped<Option<String>>,
        expected: Option<&SyncRecord>,
        detected_language: Option<&str>,
    ) -> SyncResult<()> {
        let Some(current) = self.state.books.get(key) else {
            return Ok(());
        };
        if let Some(original) = expected
            && !current.can_apply_download(original, file_type)
        {
            return Ok(());
        }
        let root = SyncStorage::book_directory(key, current.deleted);

        if let Some(existing) = library::load_metadata_at(&root)
            && file_type != SyncFileType::Sasayaki
        {
            let app_directory = library::app_dir(app());
            let old_path = if file_type == SyncFileType::Epub {
                existing.epub.as_ref().map(|epub| root.join(epub))
            } else {
                existing.cover.as_ref().map(|cover| {
                    if cover.starts_with('/') {
                        std::path::PathBuf::from(cover)
                    } else {
                        app_directory.join(cover)
                    }
                })
            };
            let new_path = path.map(|path| app_directory.join(path));
            if let Some(old_path) = &old_path
                && Some(old_path) != new_path.as_ref()
            {
                library::delete(old_path)?;
            }

            let mut metadata = existing;
            if file_type == SyncFileType::Epub {
                metadata.epub = path.and_then(|path| path.rsplit('/').next()).map(str::to_string);
                if metadata.epub.is_some() {
                    metadata.epub_removed = None;
                }
                if metadata.book_language.is_none()
                    && let Some(lang) = detected_language
                {
                    metadata.book_language = Some(lang.to_string());
                }
            }
            if file_type == SyncFileType::Cover {
                metadata.cover = path.map(str::to_string);
            }

            library::save_metadata(&metadata, &root)?;
        }
        if file_type == SyncFileType::Sasayaki && path.is_none() {
            library::delete(&root.join(SASAYAKI_MATCH))?;
        }

        if let Some(record) = self.state.books.get_mut(key) {
            record.sources.insert(file_type, reference.modified);
        }

        self.save()?;
        if file_type == SyncFileType::Sasayaki {
            app()
                .emit("sync://match-changed", json!({ "key": key }))
                .ok();
        } else {
            post_books_changed();
        }
        Ok(())
    }

    pub fn merge_book(&mut self, key: &str, remote: Option<&SyncBook>) -> SyncResult<()> {
        let root = SyncStorage::resolve_book_directory(key);
        if library::load_metadata_at(&root).is_some() {
            self.prepare_book(&root);
        }
        let (Some(remote), Some(book)) = (remote, self.state.books.get(key).cloned()) else {
            let merged = match remote {
                Some(remote) => Some(remote.clone()),
                None => self.load_book(key, None)?,
            };
            if let Some(merged) = merged {
                self.apply_book(key, &merged)?;
            }
            return Ok(());
        };

        let replaced = remote.generation > book.generation && (book.attached || book.deleted);
        if replaced || (remote.deleted && remote.generation >= book.generation) {
            app()
                .emit("sync://book-replaced", json!({ "key": key }))
                .ok();
        }

        let Some(mut local) = self.load_book(key, Some(remote))? else {
            return Ok(());
        };
        if replaced {
            self.remove_book_files(key)?;
            if let Some(record) = self.state.books.get_mut(key) {
                record.cleanup.insert(book.generation);
            }
        }
        if !book.attached && book.generation == 0 {
            local.metadata = remote.metadata.clone();
        }
        if !book.attached && !book.deleted && !remote.deleted {
            local.generation = remote.generation;
        }
        let mut merged = SyncBook::merge(&local, remote);
        statistics::ReadingSession::reconcile(
            &mut merged.sessions,
            key,
            statistics::statistics_reset_time(),
        );
        self.apply_book(key, &merged)
    }

    fn on_change(&self) {
        crate::sync::gdrive::manager::schedule();
    }

    pub fn reload(&mut self) {
        wait_for_writes();
        self.state = library::read_json(&self.storage_url()).unwrap_or_default();
    }

    fn save(&self) -> SyncResult<()> {
        save_json(self.storage_url(), self.state.clone())
    }

    fn save_changes(&self, books_changed: bool) -> SyncResult<()> {
        self.save()?;
        if books_changed {
            post_books_changed();
        }
        self.on_change();
        Ok(())
    }

    pub fn mark_pending(&mut self, key: &str) -> SyncResult<()> {
        let Some(record) = self.state.books.get_mut(key) else {
            return Ok(());
        };
        if !record.pending {
            record.pending = true;
            self.save()?;
        }
        self.on_change();
        Ok(())
    }

    pub fn reset_sync_state(&mut self) -> SyncResult<()> {
        self.state.books.retain(|key, _| {
            library::load_metadata_at(&Self::resolve_book_directory(key)).is_some()
        });
        for (key, record) in &mut self.state.books {
            let root = Self::book_directory(key, false);
            let metadata = library::load_metadata_at(&root);
            let archived = metadata.is_none();
            let epub_removed = metadata
                .as_ref()
                .is_some_and(|meta| meta.epub_removed == Some(true));
            record.generation = if archived { 0 } else { 1 };
            record.deleted = archived;
            record.files = if epub_removed {
                let modified = record
                    .sources
                    .get(&SyncFileType::Epub)
                    .copied()
                    .unwrap_or(0)
                    .max(
                        record
                            .files
                            .get(&SyncFileType::Epub)
                            .map_or(0, |file| file.modified),
                    );
                HashMap::from([(
                    SyncFileType::Epub,
                    Timestamped {
                        modified,
                        value: None,
                    },
                )])
            } else {
                HashMap::new()
            };
            record.attached = false;
            record.pending = true;
            record.epub_conflict = false;
        }

        self.state.shelves_pending = true;
        self.save_changes(true)
    }

    pub fn has_data() -> bool {
        library::load_shelf_list(app())
            .values()
            .any(|shelf| shelf.value.is_some())
            || Self::book_directories().iter().any(|root| {
                let metadata = library::load_metadata_at(root);
                if metadata
                    .as_ref()
                    .and_then(|meta| meta.completed.as_ref())
                    .and_then(|completed| completed.value)
                    .is_some()
                {
                    return true;
                }
                if is_archived(root) {
                    match statistics::load_checked(root) {
                        Ok(Some(sessions)) => sessions.values().any(|change| change.value.is_some()),
                        Ok(None) => false,
                        // Conservative on unreadable statistics so we never claim the library is empty.
                        Err(_) => true,
                    }
                } else {
                    metadata.is_some_and(|metadata| {
                        metadata.epub.is_some() || metadata.epub_removed == Some(true)
                    })
                }
            })
    }

    pub fn remove_deletion_records(&mut self) -> SyncResult<()> {
        let mut cleared = Vec::new();
        for root in Self::book_directories() {
            let mut sessions = match statistics::load_checked(&root) {
                Ok(Some(sessions)) => sessions,
                Ok(None) => HashMap::new(),
                Err(error) => {
                    eprintln!(
                        "Skipping deletion-record cleanup at {} due to statistics read error: {error}",
                        root.display()
                    );
                    continue;
                }
            };
            let count = sessions.len();
            sessions.retain(|_, change| change.value.is_some());
            let has_completed = library::load_metadata_at(&root)
                .and_then(|meta| meta.completed)
                .and_then(|completed| completed.value)
                .is_some();
            if is_archived(&root) && sessions.is_empty() && !has_completed {
                let key = library::folder_key(&root);
                self.state.books.remove(&key);
                cleared.push(root);
                continue;
            }
            if sessions.len() != count {
                save_json(root.join(statistics::STATISTICS_FILE), sessions)?;
            }
            if is_archived(&root) {
                continue;
            }

            let mut records = highlights::load_highlight_records(&root);
            let count = records.len();
            records.retain(|_, change| change.value.is_some());
            if records.len() != count {
                highlights::save_records(&records, &root)?;
            }
            if let Some(mut metadata) = library::load_metadata_at(&root)
                && let Some(shelves) = metadata.shelves.as_mut()
            {
                let count = shelves.len();
                shelves.retain(|_, member| member.value);
                if shelves.len() != count {
                    library::save_metadata(&metadata, &root)?;
                }
            }
        }
        let mut shelves = library::load_shelf_list(app());
        let count = shelves.len();
        shelves.retain(|_, shelf| shelf.value.is_some());
        if shelves.len() != count {
            library::save_shelf_list(app(), &shelves)?;
        }
        let mut orders = library::load_shelf_orders(app());
        let count = orders.len();
        orders.retain(|_, order| order.value.is_some());
        if orders.len() != count {
            library::save_shelf_orders(app(), &orders)?;
        }
        self.save()?;
        for root in cleared {
            library::delete(&root)?;
        }
        Ok(())
    }

    pub fn prepare_library(&mut self) -> SyncResult<()> {
        let mut empty = Vec::new();
        for root in Self::book_directories() {
            let sessions_result = statistics::load_checked(&root);
            self.prepare_book(&root);
            if is_archived(&root) {
                let has_completed = library::load_metadata_at(&root)
                    .and_then(|meta| meta.completed)
                    .is_some();
                if has_completed {
                    continue;
                }
                match sessions_result {
                    Ok(None) => empty.push(root),
                    Ok(Some(sessions)) if sessions.is_empty() => empty.push(root),
                    Ok(Some(_)) => {}
                    Err(error) => {
                        eprintln!(
                            "Skipping auto-delete of archived statistics at {} due to read error: {error}",
                            root.display()
                        );
                    }
                }
            }
        }

        library::load_shelf_list(app());
        self.save()?;
        for root in empty {
            library::delete(&root)?;
        }
        Ok(())
    }

    pub fn prepare_book(&mut self, root: &Path) {
        let key = library::folder_key(root);
        if self.state.books.contains_key(&key) {
            return;
        }

        let archived = is_archived(root);
        let mut record = SyncRecord::new(if archived { 0 } else { 1 }, archived);
        if !archived
            && library::load_metadata_at(root).is_some_and(|meta| meta.epub_removed == Some(true))
        {
            let stamp = library::now_ms();
            record.files.insert(
                SyncFileType::Epub,
                Timestamped {
                    modified: stamp,
                    value: None,
                },
            );
            record.sources.insert(SyncFileType::Epub, stamp);
        }
        for file_type in SyncFileType::ALL_CASES {
            if self.source_url(&key, file_type).is_some() {
                record.sources.insert(file_type, library::now_ms());
            }
        }
        self.state.books.insert(key, record);
    }

    pub fn load_book(&self, key: &str, remote: Option<&SyncBook>) -> SyncResult<Option<SyncBook>> {
        let Some(record) = self.state.books.get(key) else {
            return Ok(None);
        };
        let root = Self::resolve_book_directory(key);
        let Some(metadata) = library::load_metadata_at(&root) else {
            let Some(remote) = remote.filter(|_| record.deleted) else {
                return Ok(None);
            };
            let mut book = SyncBook::new(record.generation, true, remote.metadata.clone());
            book.character_count = remote.character_count;
            book.files = record.files.clone();
            book.completed = remote.completed.clone();
            return Ok(Some(book));
        };
        let mut book = SyncBook::new(
            record.generation,
            record.deleted,
            Timestamped {
                modified: metadata.modified.unwrap_or(0),
                value: SyncMetadata {
                    title: library::display_title(&metadata),
                    author: metadata.author.clone(),
                },
            },
        );
        book.character_count = metadata.character_count.unwrap_or(0).max(
            library::load_book_info_at(&root)
                .map(|info| info.character_count as i64)
                .unwrap_or(0),
        );
        book.files = record.files.clone();
        book.sessions = statistics::load_checked(&root)?.unwrap_or_default();
        book.completed = metadata.completed.clone();

        if !record.deleted {
            if let Some(bookmark) = library::load_bookmark_at(&root) {
                book.bookmark = Some(Timestamped {
                    modified: library::apple_to_ms(bookmark.last_modified.unwrap_or(DISTANT_PAST)),
                    value: SyncBookmark {
                        character_count: bookmark.character_count as i64,
                    },
                });
            }
            if let Some(playback) = sasayaki::load_sasayaki_playback(&root) {
                book.audiobook = Some(Timestamped {
                    modified: playback.modified.unwrap_or(0),
                    value: SyncPlayback {
                        last_position: playback.last_position,
                        delay: playback.delay,
                        rate: f64::from(playback.rate),
                    },
                });
            }
            book.highlights = sync_highlights(&highlights::load_highlight_records(&root));
            book.shelves = metadata.shelves.clone().unwrap_or_default();
        }
        Ok(Some(book))
    }

    fn apply_book(&mut self, key: &str, book: &SyncBook) -> SyncResult<()> {
        let old_record = self.state.books.get(key).cloned();
        let book_url = Self::book_directory(key, false);
        let existing = library::load_metadata_at(&book_url);
        let folder = existing
            .as_ref()
            .map_or_else(|| key.to_string(), |existing| existing.folder.clone());
        let mut books_changed = existing.is_some()
            && (book.deleted
                || old_record.as_ref().map(|record| record.generation) != Some(book.generation));
        if book.deleted
            && let Some(existing) = &existing
        {
            statistics::archive(app(), existing)?;
            library::delete(&book_url)?;
        }

        let root = Self::book_directory(&folder, book.deleted);
        let stored = book.deleted && book.sessions.is_empty() && book.completed.is_none();
        let old_metadata = library::load_metadata_at(&root);
        let mut metadata = BookMetadata::new(
            old_metadata.as_ref().map_or_else(
                || book.metadata.value.title.clone(),
                |old| old.title.clone(),
            ),
            book.metadata.value.author.clone(),
            old_metadata.as_ref().and_then(|old| old.cover.clone()),
            old_metadata
                .as_ref()
                .map_or_else(|| folder.clone(), |old| old.folder.clone()),
            old_metadata
                .as_ref()
                .map_or(DISTANT_PAST, |old| old.last_access),
        );
        if let Some(old) = &old_metadata {
            metadata.id = old.id.clone();
            metadata.epub = old.epub.clone();
            metadata.epub_removed = old.epub_removed;
            metadata.series = old.series.clone();
            metadata.preserve_belldandy_fields(old);
        }
        metadata.renamed_title = (metadata.title != book.metadata.value.title)
            .then(|| book.metadata.value.title.clone());
        metadata.modified = Some(book.metadata.modified);
        metadata.character_count = Some(book.character_count);
        metadata.completed = book.completed.clone();
        let published_epub = book.files.get(&SyncFileType::Epub);
        let mut removed_remotely = false;
        let mut superseded_remotely = false;
        if !book.deleted {
            metadata.shelves = Some(book.shelves.clone());
            let local_source = old_record
                .as_ref()
                .and_then(|record| record.sources.get(&SyncFileType::Epub))
                .copied()
                .unwrap_or(i64::MIN);
            let epub_removed = match published_epub {
                None => old_metadata.as_ref().and_then(|m| m.epub_removed) == Some(true),
                Some(published) if published.modified < local_source => {
                    old_metadata.as_ref().and_then(|m| m.epub_removed) == Some(true)
                }
                Some(published)
                    if published.modified == local_source
                        && old_metadata
                            .as_ref()
                            .and_then(|m| m.epub.as_ref())
                            .is_some() =>
                {
                    false
                }
                Some(published) => published.value.is_none(),
            };
            removed_remotely =
                published_epub.is_some_and(|published| published.value.is_none() && local_source < published.modified);
            superseded_remotely = is_superseded_epub_cache(
                old_record.as_ref(),
                book.generation,
                published_epub,
            );
            if (removed_remotely || superseded_remotely)
                && let Some(epub) = metadata.epub.take()
            {
                app()
                    .emit("sync://book-replaced", json!({ "key": key }))
                    .ok();
                library::delete(&epub_url(&root, &epub))?;
                library::delete(&root.join(SASAYAKI_TRANSCRIPT))?;
                library::delete(&root.join(crate::transcriber::verdandi::ENGLISH_TRANSCRIPT_FILE))?;
            }
            metadata.epub_removed = epub_removed.then_some(true);
            if let Some(bookmark) = &book.bookmark {
                metadata.last_access = metadata
                    .last_access
                    .max(library::ms_to_apple(bookmark.modified));
            }
        }

        if !stored && Some(&metadata) != old_metadata.as_ref() {
            fs::create_dir_all(&root)?;
            library::save_metadata(&metadata, &root)?;
            books_changed = true;
        }

        let mut record = self
            .state
            .books
            .get(key)
            .cloned()
            .unwrap_or_else(|| SyncRecord::new(book.generation, book.deleted));

        record.generation = book.generation;
        record.deleted = book.deleted;
        record.files = book.files.clone();
        record.attached = true;
        if !book.deleted {
            let local_source = old_record
                .as_ref()
                .and_then(|old| old.sources.get(&SyncFileType::Epub))
                .copied();
            if superseded_remotely {
                record.sources.remove(&SyncFileType::Epub);
                record.epub_conflict = false;
            } else if removed_remotely
                && let Some(published) = published_epub
            {
                record.sources.insert(SyncFileType::Epub, published.modified);
                record.epub_conflict = false;
            } else {
                record.epub_conflict = has_unpublished_epub_conflict(
                    metadata.epub.is_some(),
                    local_source,
                    published_epub,
                );
            }
        } else {
            record.epub_conflict = false;
        }
        let old_sessions = statistics::load_checked(&root)?.unwrap_or_default();
        if book.sessions != old_sessions {
            save_json(root.join(STATISTICS), book.sessions.clone())?;
            books_changed = true;
        }
        if !book.deleted {
            statistics::restore(app(), &folder)?;

            let mut bookmark = library::load_bookmark_at(&root);
            let bookmark_changed = book.bookmark.as_ref().is_some_and(|change| {
                bookmark
                    .as_ref()
                    .map(|bookmark| bookmark.character_count as i64)
                    != Some(change.value.character_count)
            });
            if let Some(change) = &book.bookmark {
                let modified = library::apple_to_ms(
                    bookmark
                        .as_ref()
                        .and_then(|bookmark| bookmark.last_modified)
                        .unwrap_or(DISTANT_PAST),
                );
                if bookmark_changed {
                    books_changed = true;
                    let position = library::load_book_info_at(&root).and_then(|info| {
                        info.resolve_character_position(change.value.character_count as usize)
                    });
                    bookmark = Some(Bookmark {
                        chapter_index: position.map_or(0, |position| position.0),
                        progress: position.map_or(0.0, |position| position.1),
                        character_count: change.value.character_count as usize,
                        last_modified: None,
                    });
                }
                if bookmark_changed || modified != change.modified {
                    let bookmark = bookmark.as_mut().unwrap();
                    bookmark.last_modified = Some(library::ms_to_apple(change.modified));
                    save_json(root.join(library::BOOKMARK_FILE), bookmark.clone())?;
                }
            }

            if sync_highlights(&highlights::load_highlight_records(&root)) != book.highlights {
                let records: HighlightRecords = book
                    .highlights
                    .iter()
                    .map(|(id, record)| {
                        (
                            id.clone(),
                            record
                                .replacing(record.value.as_ref().map(|value| value.highlight(id))),
                        )
                    })
                    .collect();
                highlights::save_records(&records, &root)?;
            }

            if let Some(change) = &book.audiobook {
                let mut playback = sasayaki::load_sasayaki_playback(&root).unwrap_or_default();
                let synced_playback = &change.value;
                if playback.modified != Some(change.modified)
                    || playback.last_position != synced_playback.last_position
                    || playback.delay != synced_playback.delay
                    || playback.rate != synced_playback.rate as f32
                {
                    playback.last_position = synced_playback.last_position;
                    playback.delay = synced_playback.delay;
                    playback.rate = synced_playback.rate as f32;
                    playback.modified = Some(change.modified);
                    sasayaki::save_sasayaki_playback(&playback, &root)?;
                }
            }
            app()
                .emit(
                    "sync://book-applied",
                    json!({ "key": key, "book": book, "bookmarkChanged": bookmark_changed }),
                )
                .ok();
        } else {
            for file_type in [SyncFileType::Epub, SyncFileType::Sasayaki] {
                record.sources.remove(&file_type);
            }
            if old_record
                .as_ref()
                .is_none_or(|old| !old.deleted || old.generation != book.generation)
            {
                record.sources.remove(&SyncFileType::Cover);
            }
        }

        self.state.books.insert(key.to_string(), record);
        self.clear_unused_cover(key, Some(&book.sessions))?;
        if self.state.books.get(key) != old_record.as_ref() {
            self.save()?;
        }
        if stored {
            library::delete(&root)?;
        }
        if books_changed {
            post_books_changed();
        }
        Ok(())
    }

    pub fn handle_book_import(&mut self, book: &BookMetadata, root: &Path) -> SyncResult<()> {
        let key: String = book.folder.nfc().collect();
        let archive_url = Self::book_directory(&book.folder, true);
        if library::load_metadata_at(&archive_url).is_some() {
            self.prepare_book(&archive_url);
        }
        if let Some(old_record) = self
            .state
            .books
            .get(&key)
            .filter(|record| record.deleted)
            .cloned()
        {
            let mut record = SyncRecord::new((old_record.generation + 1).max(1), false);
            record.attached = old_record.attached || old_record.generation > 0;
            record.cleanup = old_record.cleanup;
            record.cleanup.insert(old_record.generation);
            self.state.books.insert(key.clone(), record);
        }

        let mut metadata = book.clone();
        metadata.modified = Some(library::now_ms());
        library::save_metadata(&metadata, root)?;
        statistics::restore(app(), &book.folder)?;
        self.prepare_book(root);

        for file_type in SyncFileType::ALL_CASES {
            if self.source_url(&key, file_type).is_some() {
                self.mark_file_changed(&key, file_type);
            }
        }

        let record = self.state.books.get_mut(&key).unwrap();
        record.cleanup.insert(record.generation);
        record.pending = true;
        record.epub_conflict = false;
        self.save_changes(true)
    }

    pub fn handle_epub_removal(&mut self, folder: &str, cover_changed: bool) -> SyncResult<()> {
        let key: String = folder.nfc().collect();
        self.prepare_book(&Self::resolve_book_directory(folder));
        self.mark_file_changed(&key, SyncFileType::Epub);
        if cover_changed {
            self.mark_file_changed(&key, SyncFileType::Cover);
        }
        let record = self.state.books.get_mut(&key).unwrap();
        record.cleanup.insert(record.generation);
        record.epub_conflict = false;
        self.save_changes(true)
    }

    pub fn is_epub_removed(&self, folder: &str) -> bool {
        let key: String = folder.nfc().collect();
        let root = Self::book_directory(folder, false);
        if library::load_metadata_at(&root).is_some_and(|meta| meta.epub_removed == Some(true)) {
            return true;
        }
        let Some(record) = self.state.books.get(&key) else {
            return false;
        };
        let published = record.files.get(&SyncFileType::Epub);
        if record
            .sources
            .get(&SyncFileType::Epub)
            .is_some_and(|&source| published.is_none_or(|file| source > file.modified))
        {
            return true;
        }
        published.is_some_and(|file| file.value.is_none())
    }

    pub fn delete_local_book(&mut self, key: &str) -> SyncResult<()> {
        let root = Self::book_directory(key, false);
        let Some(mut metadata) = library::load_metadata_at(&root) else {
            return Ok(());
        };
        let Some(epub) = metadata.epub.take() else {
            return Ok(());
        };
        library::delete(&epub_url(&root, &epub))?;
        library::save_metadata(&metadata, &root)?;

        if let Some(record) = self.state.books.get_mut(key) {
            record.sources.remove(&SyncFileType::Epub);
            record.epub_conflict = false;
        }
        self.save()?;
        post_books_changed();
        Ok(())
    }

    pub fn delete_book(&mut self, key: &str) -> SyncResult<()> {
        let root = Self::book_directory(key, false);
        if let Some(metadata) = library::load_metadata_at(&root) {
            statistics::archive(app(), &metadata)?;
        }
        let archive = Self::book_directory(key, true);
        let archive_sessions = statistics::load_checked(&archive)?.unwrap_or_default();
        let completion = library::load_metadata_at(&archive).and_then(|meta| meta.completed);
        let has_live_sessions = archive_sessions
            .values()
            .any(|change| change.value.is_some());
        let stored = archive_sessions.is_empty() && completion.is_none();

        let Some(record) = self.state.books.get_mut(key) else {
            library::delete(&root)?;
            if stored {
                library::delete(&archive)?;
            }
            post_books_changed();
            return Ok(());
        };
        if !has_live_sessions
            && completion.is_none()
            && !record.attached
            && !crate::sync::gdrive::manager::enabled()
        {
            self.state.books.remove(key);
            self.save()?;
            library::delete(&archive)?;
            library::delete(&root)?;
            post_books_changed();
            return Ok(());
        }
        record.deleted = true;
        record.pending = true;
        record.cleanup.insert(record.generation);
        record.files.remove(&SyncFileType::Epub);
        record.files.remove(&SyncFileType::Sasayaki);
        record.sources.remove(&SyncFileType::Epub);
        record.sources.remove(&SyncFileType::Sasayaki);

        self.save_changes(true)?;
        library::delete(&root)?;
        if stored {
            library::delete(&archive)?;
        }

        self.clear_unused_cover(key, None)?;
        self.save_changes(true)
    }

    pub fn handle_book_change(&mut self, folder: &str) -> SyncResult<()> {
        let key: String = folder.nfc().collect();
        if !self.state.books.contains_key(&key) {
            let root = Self::resolve_book_directory(folder);
            self.prepare_book(&root);
            self.save()?;
        }
        self.mark_pending(&key)
    }

    fn mark_file_changed(&mut self, key: &str, file_type: SyncFileType) {
        let Some(record) = self.state.books.get_mut(key) else {
            return;
        };
        let previous = record
            .sources
            .get(&file_type)
            .copied()
            .unwrap_or(i64::MIN)
            .max(
                record
                    .files
                    .get(&file_type)
                    .map_or(i64::MIN, |file| file.modified),
            );
        let stamp = library::now_ms().max(previous.saturating_add(1));
        record.sources.insert(file_type, stamp);
        record.pending = true;
    }

    pub fn save_sasayaki_match(
        &mut self,
        match_data: &SasayakiMatchData,
        folder: &str,
        root: &Path,
    ) -> SyncResult<()> {
        let key: String = folder.nfc().collect();
        self.prepare_book(root);
        write_atomic(&root.join(SASAYAKI_MATCH), &serde_json::to_vec(match_data)?)?;
        self.mark_file_changed(&key, SyncFileType::Sasayaki);
        self.save_changes(false)
    }

    pub fn handle_shelves_change(&mut self) -> SyncResult<()> {
        self.state.shelves_pending = true;
        self.save_changes(true)
    }

    pub fn apply_shelves(&self, shelves: &SyncShelves) -> SyncResult<()> {
        if shelves != &SyncShelves::local() {
            library::save_shelf_list(app(), &shelves.shelves)?;
            library::save_shelf_orders(app(), &shelves.orders)?;
            post_books_changed();
        }
        Ok(())
    }

    pub fn source_url(&self, key: &str, file_type: SyncFileType) -> Option<PathBuf> {
        let root = Self::resolve_book_directory(key);
        let metadata = library::load_metadata_at(&root);
        match file_type {
            SyncFileType::Epub => metadata?.epub.map(|epub| epub_url(&root, &epub)),
            SyncFileType::Cover => library::cover_url(app(), &metadata?),
            SyncFileType::Sasayaki => {
                let url = root.join(SASAYAKI_MATCH);
                url.exists().then_some(url)
            }
        }
    }

    fn clear_unused_cover(&mut self, key: &str, sessions: Option<&Sessions>) -> SyncResult<()> {
        let Some(record) = self.state.books.get_mut(key) else {
            return Ok(());
        };
        if !record.deleted {
            return Ok(());
        }

        let loaded;
        let sessions = match sessions {
            Some(sessions) => sessions,
            None => {
                loaded = statistics::load_folder_checked(app(), key)?;
                &loaded
            }
        };
        if sessions.values().all(|change| change.value.is_none()) {
            let root = Self::resolve_book_directory(key);
            if let Some(mut metadata) = library::load_metadata_at(&root)
                && let Some(cover) = library::cover_url(app(), &metadata)
            {
                library::delete(&cover)?;
                metadata.cover = None;
                library::save_metadata(&metadata, &root)?;
            }
            let published = record.files.get(&SyncFileType::Cover);
            if published
                .and_then(|published| published.value.as_ref())
                .is_none()
                && record
                    .sources
                    .get(&SyncFileType::Cover)
                    .copied()
                    .unwrap_or(i64::MIN)
                    <= published.map_or(i64::MIN, |published| published.modified)
            {
                return Ok(());
            }

            let modified = library::now_ms();
            record.files.insert(
                SyncFileType::Cover,
                Timestamped {
                    modified,
                    value: None,
                },
            );
            record.sources.insert(SyncFileType::Cover, modified);
            record.cleanup.insert(record.generation);
            record.pending = true;
        }
        Ok(())
    }

    fn remove_book_files(&mut self, key: &str) -> SyncResult<()> {
        let root = Self::resolve_book_directory(key);
        if let Some(mut metadata) = library::load_metadata_at(&root) {
            if let Some(epub) = &metadata.epub {
                library::delete(&epub_url(&root, epub))?;
            }
            if let Some(cover) = library::cover_url(app(), &metadata) {
                library::delete(&cover)?;
            }

            library::delete(&root.join(library::BOOKINFO_FILE))?;
            library::delete(&root.join(SASAYAKI_MATCH))?;
            library::delete(&root.join(SASAYAKI_TRANSCRIPT))?;
            library::delete(&root.join(crate::transcriber::verdandi::ENGLISH_TRANSCRIPT_FILE))?;
            library::delete(&root.join(library::BOOKMARK_FILE))?;
            library::delete(&root.join(HIGHLIGHTS))?;
            library::delete(&root.join(library::PAGES_FILE))?;

            if let Some(mut playback) = sasayaki::load_sasayaki_playback(&root) {
                playback.last_position = 0.0;
                playback.delay = 0.0;
                playback.rate = 1.0;
                playback.modified = None;
                sasayaki::save_sasayaki_playback(&playback, &root)?;
            }

            metadata.epub = None;
            metadata.epub_removed = None;
            metadata.cover = None;
            library::save_metadata(&metadata, &root)?;
        }

        if let Some(record) = self.state.books.get_mut(key) {
            record.sources = HashMap::new();
        }
        Ok(())
    }

    pub fn book_directories() -> Vec<PathBuf> {
        let books_directory = library::books_dir(app());
        [
            books_directory.clone(),
            books_directory.join(STATISTICS_ARCHIVE),
        ]
        .iter()
        .flat_map(|directory| {
            fs::read_dir(directory)
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| library::load_metadata_at(path).is_some())
                .collect::<Vec<_>>()
        })
        .collect()
    }

    pub fn book_directory(folder: &str, archived: bool) -> PathBuf {
        let mut parent = library::books_dir(app());
        if archived {
            parent = parent.join(STATISTICS_ARCHIVE);
        }
        library::folder_path(&parent, folder)
    }

    pub fn resolve_book_directory(folder: &str) -> PathBuf {
        let book_url = Self::book_directory(folder, false);
        if library::load_metadata_at(&book_url).is_some() {
            book_url
        } else {
            Self::book_directory(folder, true)
        }
    }

    pub fn handle_sessions_change(&mut self, folder: &str, sessions: &Sessions) -> SyncResult<()> {
        let key: String = folder.nfc().collect();
        if !self.state.books.contains_key(&key) {
            let root = Self::resolve_book_directory(folder);
            self.prepare_book(&root);
            self.save()?;
        }
        if self
            .state
            .books
            .get(&key)
            .is_some_and(|record| record.deleted)
        {
            self.clear_unused_cover(&key, Some(sessions))?;
            if let Some(record) = self.state.books.get_mut(&key) {
                record.pending = true;
            }
            self.save_changes(false)
        } else {
            self.mark_pending(&key)
        }
    }

    fn storage_url(&self) -> PathBuf {
        library::books_dir(app()).join(".sync.json")
    }
}

pub fn sync_highlights(
    records: &HighlightRecords,
) -> HashMap<String, Timestamped<Option<SyncHighlight>>> {
    records
        .iter()
        .map(|(id, record)| {
            (
                id.clone(),
                record.replacing(record.value.as_ref().map(SyncHighlight::new)),
            )
        })
        .collect()
}

fn is_archived(root: &Path) -> bool {
    root.parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == STATISTICS_ARCHIVE)
}

fn epub_url(root: &Path, epub: &str) -> PathBuf {
    library::find_path(root, epub).unwrap_or_else(|| root.join(epub))
}

/// Only evict a local EPUB cache when it can be identified as a previously published copy
/// from this exact sync record (never delete an unpublished local edit or re-import).
fn is_superseded_epub_cache(
    old_record: Option<&SyncRecord>,
    generation: i64,
    published: Option<&Timestamped<Option<String>>>,
) -> bool {
    let Some(old) = old_record else {
        return false;
    };
    let Some(published) = published else {
        return false;
    };
    if !old.attached || old.deleted || old.generation != generation || published.value.is_none() {
        return false;
    }
    let Some(&local_source) = old.sources.get(&SyncFileType::Epub) else {
        return false;
    };
    let Some(previous) = old.files.get(&SyncFileType::Epub) else {
        return false;
    };
    previous.value.is_some() && previous.modified == local_source && local_source < published.modified
}

/// True when a local EPUB exists and was NOT evicted as a cached copy, yet the remote published
/// EPUB has a newer timestamp (e.g., remote 100 -> unpublished local re-import 200 -> remote 300).
/// Marking `epub_conflict` blocks automatic/bulk download from overwriting the unpublished local EPUB.
fn has_unpublished_epub_conflict(
    has_local_epub: bool,
    local_source: Option<i64>,
    published: Option<&Timestamped<Option<String>>>,
) -> bool {
    has_local_epub
        && local_source.is_some_and(|source| {
            published.is_some_and(|remote| remote.value.is_some() && source < remote.modified)
        })
}

fn is_clean_placeholder(
    book: &BookMetadata,
    is_pending: bool,
    has_sessions: bool,
    has_completed: bool,
    has_bookmark: bool,
    has_highlights: bool,
) -> bool {
    if is_pending || has_sessions || has_completed || has_bookmark || has_highlights {
        return false;
    }
    if book.renamed_title.is_some() {
        return false;
    }
    if book
        .shelves
        .as_ref()
        .is_some_and(|shelves| shelves.values().any(|member| member.value))
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn superseded_epub_cache_protects_unpublished_local_epub() {
        let mut record = SyncRecord::new(1, false);
        record.attached = true;
        record.files.insert(
            SyncFileType::Epub,
            Timestamped {
                modified: 100,
                value: Some("book.epub".to_string()),
            },
        );
        // Local source was modified locally (200 != 100), not yet published
        record.sources.insert(SyncFileType::Epub, 200);
        let incoming = Timestamped {
            modified: 300,
            value: Some("300-book.epub".to_string()),
        };
        assert!(!is_superseded_epub_cache(Some(&record), 1, Some(&incoming)));

        // After merging remote=300, conflict flag prevents Download All from overwriting local 200
        let mut merged = record.clone();
        merged.files.insert(SyncFileType::Epub, incoming.clone());
        merged.epub_conflict = has_unpublished_epub_conflict(
            true,
            record.sources.get(&SyncFileType::Epub).copied(),
            Some(&incoming),
        );
        assert!(merged.epub_conflict);
        assert!(!merged.needs_download(SyncFileType::Epub));

        // When local_source matches previously published modified (100 == 100), it IS a cached copy
        record.sources.insert(SyncFileType::Epub, 100);
        assert!(is_superseded_epub_cache(Some(&record), 1, Some(&incoming)));

        // Unattached local book is never treated as superseded
        record.attached = false;
        assert!(!is_superseded_epub_cache(Some(&record), 1, Some(&incoming)));
    }

    #[test]
    fn clean_placeholder_preserves_pending_and_local_metadata() {
        let mut meta = BookMetadata::new("Title".into(), None, None, "Title".into(), 0.0);
        assert!(is_clean_placeholder(&meta, false, false, false, false, false));
        assert!(!is_clean_placeholder(&meta, true, false, false, false, false));
        assert!(!is_clean_placeholder(&meta, false, false, false, true, false));
        assert!(!is_clean_placeholder(&meta, false, false, false, false, true));

        meta.renamed_title = Some("Custom".into());
        assert!(!is_clean_placeholder(&meta, false, false, false, false, false));
        meta.renamed_title = None;

        meta.shelves = Some(HashMap::from([(
            "Reading".into(),
            Timestamped {
                modified: 1,
                value: true,
            },
        )]));
        assert!(!is_clean_placeholder(&meta, false, false, false, false, false));
    }
}
