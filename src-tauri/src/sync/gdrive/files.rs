use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use tokio::sync::Notify;
use unicode_normalization::UnicodeNormalization;

use crate::library::{self, BookMetadata};
use crate::statistics;
use crate::sync::client::{self, GoogleDriveError, Meter};
use crate::sync::gdrive::handler as drive;
use crate::sync::gdrive::listing::Listing;
use crate::sync::gdrive::manager::{
    self, Direction, Job, Moving, Phase, Progress, QueueItem, Transfer, TransferState, book_title,
    publish, record_book, shared, state_folder, store,
};
use crate::sync::gdrive::state::read_state;
use crate::sync::model::{SyncBook, SyncError, SyncFileType, SyncResult};
use crate::sync::storage::{SASAYAKI_MATCH, SyncRecord, SyncStorage};
use crate::sync::{app, task};

static WAKE: LazyLock<Notify> = LazyLock::new(Notify::new);
const EPUB_SLOTS: usize = 4;

pub(super) async fn run() -> SyncResult<bool> {
    enqueue(true);
    let listing = Arc::new(if shared().progress.is_some() {
        Listing::list().await?
    } else {
        Listing::default()
    });
    count_sizes(&listing);
    let workers = (0..8)
        .map(|_| {
            let listing = listing.clone();
            async move { work(&listing).await }
        })
        .collect();
    let ticker = async {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            manager::sample();
            publish();
        }
    };
    let result = tokio::select! {
        result = task::concurrent(workers) => result,
        _ = ticker => Ok(()),
    };
    result?;
    manager::save_cache()?;
    if shared().cache.replaced_root && drive::remove_replaced().await.is_ok() {
        shared().cache.replaced_root = false;
        manager::save_cache()?;
    }
    Ok(listing.published.load(Ordering::SeqCst))
}

pub(super) async fn wait_for_priority_downloads() {
    loop {
        let notified = WAKE.notified();
        if shared().priority == 0 {
            return;
        }
        notified.await;
    }
}

async fn work(listing: &Listing) -> SyncResult<()> {
    loop {
        task::check_cancellation()?;
        let notified = WAKE.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let next = {
            let mut manager = shared();
            let epubs = manager.epubs < EPUB_SLOTS && manager.priority == 0;
            let index = manager.jobs.iter().position(|job| !job.epub || epubs);
            if index.is_none() && manager.jobs.is_empty() && manager.active == 0 {
                return Ok(());
            }
            index.map(|index| {
                let job = manager.jobs.remove(index).unwrap();
                manager.active += 1;
                manager.epubs += job.epub as usize;
                job
            })
        };
        let Some(job) = next else {
            client::cancellable(notified).await?;
            continue;
        };

        set_current_transfer(&job.key);
        let lock = lock(&job.key);
        let result = async {
            let _guard = client::cancellable(lock.lock()).await?;
            sync_files(&job.key, listing).await?;
            if job.epub && wants_epub(&job.key) {
                download_file(&job.key, SyncFileType::Epub, &|_| {}, listing).await?;
            }
            SyncResult::Ok(())
        }
        .await;
        let deferred = !job.epub && result.is_ok() && wants_epub(&job.key);
        let succeeded = result.is_ok();
        let recorded = record_book(&job.key, Phase::File, result);
        {
            let mut manager = shared();
            manager.active -= 1;
            manager.epubs -= job.epub as usize;
            if job.epub && succeeded {
                manager.downloads.remove(&job.key);
            }
            if deferred {
                manager.jobs.push_back(Job {
                    key: job.key.clone(),
                    epub: true,
                });
            }
            if recorded.is_err() {
                manager.jobs.clear();
            }
        }
        finish_transfer(&job.key, !deferred && recorded.is_ok());
        WAKE.notify_waiters();
        recorded?;
    }
}

pub(super) fn lock(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    shared().locks.entry(key.to_string()).or_default().clone()
}

pub(super) fn missing_books() -> Vec<String> {
    store()
        .state()
        .books
        .iter()
        .filter(|(_, record)| missing_epub(record))
        .map(|(key, _)| key.clone())
        .collect()
}

fn missing_epub(record: &SyncRecord) -> bool {
    record.needs_download(SyncFileType::Epub)
        && record
            .files
            .get(&SyncFileType::Epub)
            .is_some_and(|file| file.value.is_some())
}

type PendingFile = (SyncFileType, Direction, Option<u64>);

fn pending_files(
    store: &SyncStorage,
    key: &str,
    record: &SyncRecord,
    epub: bool,
    listing: Option<&Listing>,
) -> Vec<PendingFile> {
    let mut files = Vec::new();
    for file_type in SyncFileType::ALL_CASES
        .into_iter()
        .filter(|&file_type| !record.deleted || file_type == SyncFileType::Cover)
    {
        let published = record.files.get(&file_type);
        if record.needs_upload(file_type) {
            let size = store
                .source_url(key, file_type)
                .and_then(|url| std::fs::metadata(url).ok())
                .map_or(0, |metadata| metadata.len());
            files.push((file_type, Direction::Upload, Some(size)));
        } else if (file_type != SyncFileType::Epub || epub)
            && record.needs_download(file_type)
            && let Some(name) = published.and_then(|file| file.value.as_ref())
        {
            let size = listing.and_then(|listing| listing.size(key, record.generation, name));
            files.push((file_type, Direction::Download, size));
        }
    }
    files
}

fn count(manager: &mut manager::GoogleDriveSyncManager, key: &str, files: &[PendingFile]) {
    for &(file_type, direction, size) in files {
        let Some(size) = size else { continue };
        let flow = match direction {
            Direction::Download => &mut manager.download_flow,
            _ => &mut manager.upload_flow,
        };
        if flow.counted.insert(format!("{key}/{file_type:?}")) {
            flow.total += size;
        }
    }
}

fn count_sizes(listing: &Listing) {
    let downloads = shared().downloads.clone();
    let keys: Vec<String> = shared()
        .transfers
        .iter()
        .map(|item| item.key.clone())
        .collect();
    let pending: Vec<(String, Vec<PendingFile>)> = {
        let store = store();
        keys.into_iter()
            .filter_map(|key| {
                let record = store.state().books.get(&key)?;
                let files = pending_files(
                    &store,
                    &key,
                    record,
                    downloads.contains(&key),
                    Some(listing),
                );
                Some((key, files))
            })
            .collect()
    };
    let mut manager = shared();
    for (key, files) in pending {
        count(&mut manager, &key, &files);
        if let Some(item) = manager.transfers.iter_mut().find(|item| item.key == key) {
            item.size = files.iter().map(|file| file.2).sum();
        }
    }
}

fn begin(key: &str, file_type: SyncFileType, direction: Direction, total: u64) -> Arc<Meter> {
    let meter = Meter::new();
    let mut manager = shared();
    count(&mut manager, key, &[(file_type, direction, Some(total))]);
    manager.interrupted.remove(key);
    manager.moving.insert(
        key.to_string(),
        Moving {
            direction,
            meter: meter.clone(),
            total,
        },
    );
    meter
}

fn end<T, E>(key: &str, result: &Result<T, E>) {
    let mut manager = shared();
    let Some(moving) = manager.moving.remove(key) else {
        return;
    };
    if result.is_ok() {
        match moving.direction {
            Direction::Download => manager.download_flow.done += moving.total,
            _ => manager.upload_flow.done += moving.total,
        }
        return;
    }
    let transfer = Transfer {
        direction: moving.direction,
        done: moving.meter.bytes().min(moving.total),
        total: moving.total,
        state: TransferState::Interrupted,
    };
    manager.interrupted.insert(key.to_string(), transfer);
}

fn wants_epub(key: &str) -> bool {
    let requested = shared().downloads.contains(key);
    requested && store().state().books.get(key).is_some_and(missing_epub)
}

async fn sync_files(key: &str, listing: &Listing) -> SyncResult<()> {
    let mut result = Ok(());
    for file_type in SyncFileType::ALL_CASES {
        task::check_cancellation()?;
        let transferred = async {
            upload_file(key, file_type, listing).await?;
            if file_type != SyncFileType::Epub {
                download_file(key, file_type, &|_| {}, listing).await?;
            }
            SyncResult::Ok(())
        }
        .await;
        result = result.and(transferred);
    }
    result.and(cleanup_files(key, listing).await)
}

fn transfer_direction(record: &SyncRecord, epub: bool) -> Option<Direction> {
    let upload = SyncFileType::ALL_CASES
        .into_iter()
        .any(|kind| record.needs_upload(kind));
    let download = SyncFileType::ALL_CASES
        .into_iter()
        .any(|kind| (kind != SyncFileType::Epub || epub) && record.needs_download(kind));
    match (upload, download) {
        (true, true) => Some(Direction::Both),
        (true, false) => Some(Direction::Upload),
        (false, true) => Some(Direction::Download),
        (false, false) => None,
    }
}

pub(super) fn enqueue(reset: bool) {
    let downloads = shared().downloads.clone();
    let (keys, transfers, epubs, pending) = {
        let store = store();
        let mut keys: Vec<String> = store.state().books.keys().cloned().collect();
        keys.sort();
        let pending: Vec<(String, Vec<PendingFile>)> = keys
            .iter()
            .map(|key| {
                let record = &store.state().books[key];
                let files = pending_files(&store, key, record, downloads.contains(key), None);
                (key.clone(), files)
            })
            .collect();
        let transfers: Vec<QueueItem> = keys
            .iter()
            .zip(&pending)
            .filter_map(|(key, (_, files))| {
                let record = &store.state().books[key];
                let direction = transfer_direction(record, downloads.contains(key))?;
                let metadata = (!record.deleted)
                    .then(|| library::load_metadata_at(&SyncStorage::book_directory(key, false)))
                    .flatten();
                Some(QueueItem {
                    key: key.clone(),
                    title: metadata
                        .as_ref()
                        .map(library::display_title)
                        .unwrap_or_else(|| book_title(key, record.deleted)),
                    book_id: metadata.as_ref().map(|metadata| metadata.id.clone()),
                    cover: metadata.is_some_and(|metadata| metadata.cover.is_some()),
                    size: files.iter().map(|file| file.2).sum(),
                    direction: Some(direction),
                    error: None,
                    transfer: None,
                })
            })
            .collect();
        let epubs: HashSet<String> = pending
            .iter()
            .filter(|(_, files)| files.iter().any(|file| file.0 == SyncFileType::Epub))
            .map(|(key, _)| key.clone())
            .collect();
        (keys, transfers, epubs, pending)
    };
    {
        let mut manager = shared();
        if reset {
            manager.jobs.clear();
            manager.active = 0;
            manager.epubs = 0;
            manager.transfers.clear();
            manager.progress = None;
            manager.moving.clear();
            manager.interrupted.clear();
            manager.upload_flow = Default::default();
            manager.download_flow = Default::default();
        }
        for (key, files) in &pending {
            count(&mut manager, key, files);
        }
        for key in keys {
            if manager.jobs.iter().any(|job| job.key == key) {
                continue;
            }
            let epub = epubs.contains(&key);
            manager.jobs.push_back(Job { key, epub });
        }
        for item in transfers {
            if manager
                .transfers
                .iter()
                .any(|queued| queued.key == item.key)
            {
                continue;
            }
            manager.transfers.push(item);
            manager
                .progress
                .get_or_insert(Progress {
                    done: 0,
                    total: 0,
                    current: Vec::new(),
                    upload: None,
                    download: None,
                })
                .total += 1;
        }
    }
    WAKE.notify_waiters();
    publish();
}

fn set_current_transfer(key: &str) {
    if let Some(progress) = &mut shared().progress {
        progress.current.push(key.to_string());
    }
    publish();
}

fn finish_transfer(key: &str, finished: bool) {
    {
        let mut manager = shared();
        if let Some(progress) = &mut manager.progress {
            progress.current.retain(|current| current != key);
        }
        if !finished || !manager.transfers.iter().any(|item| item.key == key) {
            drop(manager);
            publish();
            return;
        }
        if let Some(progress) = &mut manager.progress {
            progress.done += 1;
        }
        if !manager
            .book_errors
            .contains_key(&(key.to_string(), Phase::File))
        {
            manager.transfers.retain(|item| item.key != key);
        }
    }
    publish();
}

pub async fn download_book(
    book: &BookMetadata,
    on_progress: &(dyn Fn(f64) + Sync),
) -> SyncResult<BookMetadata> {
    if crate::sync::settings().enable_sync && !crate::sync::auth::is_authenticated() {
        return Err(
            GoogleDriveError::Unavailable("Not authenticated\nPlease sign in".into()).into(),
        );
    }
    if !manager::enabled() {
        return Err(GoogleDriveError::Api(
            "Turn on Google Drive sync to download this book.".into(),
        )
        .into());
    }
    let key: String = book.folder.nfc().collect();
    manager::sync(Some(book.clone())).await;
    let (unsupported_format, error_message) = {
        let manager = shared();
        let book_error = manager.book_errors.get(&(key.clone(), Phase::State));
        (
            manager.unsupported_format,
            manager
                .error_message
                .clone()
                .or_else(|| book_error.map(|error| error.message.clone())),
        )
    };
    if unsupported_format {
        return Err(SyncError::UnsupportedVersion);
    }
    if let Some(error_message) = error_message {
        return Err(GoogleDriveError::Api(error_message).into());
    }

    task::check_cancellation()?;

    let root = SyncStorage::book_directory(&book.folder, false);
    if store()
        .state()
        .books
        .get(&key)
        .is_some_and(|record| record.deleted)
    {
        return Err(GoogleDriveError::Api("This book was deleted.".to_string()).into());
    }

    let has_epub = store()
        .state()
        .books
        .get(&key)
        .and_then(|record| record.files.get(&SyncFileType::Epub))
        .is_some_and(|file| file.value.is_some());
    if manager::enabled() && has_epub {
        shared().priority += 1;
        let result = async {
            let lock = lock(&key);
            let _guard = client::cancellable(lock.lock()).await?;
            download_file(&key, SyncFileType::Epub, on_progress, &Listing::default()).await
        }
        .await;
        shared().priority -= 1;
        WAKE.notify_waiters();
        result?;
    }

    task::check_cancellation()?;

    let metadata = library::load_metadata_at(&root).unwrap_or_else(|| book.clone());
    if metadata.epub.is_none() {
        return Err(
            GoogleDriveError::Api("This book has not been uploaded yet.".to_string()).into(),
        );
    }
    Ok(metadata)
}

const MAX_PATH_COMPONENT_UTF8_BYTES: usize = 255;

fn fit_utf8_bytes(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

fn versioned_upload_name(source: i64, file_name: &str) -> String {
    let extension = file_name
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .filter(|ext| (1..=10).contains(&ext.len()) && ext.chars().all(char::is_alphanumeric))
        .map(|ext| format!(".{ext}"))
        .unwrap_or_default();
    let stem = file_name.strip_suffix(&extension).unwrap_or(file_name);
    let prefixed = format!("{source}-{stem}");
    let budget = MAX_PATH_COMPONENT_UTF8_BYTES.saturating_sub(extension.len());
    format!("{}{}", fit_utf8_bytes(&prefixed, budget), extension)
}

fn upload_name(record: &SyncRecord, file_type: SyncFileType, source: i64, file_name: &str) -> String {
    let nfc_name: String = file_name.nfc().collect();
    let needs_versioning = match file_type {
        SyncFileType::Sasayaki => true,
        // Version any re-upload after a previous publication or removal tombstone so
        // Drive's name-based deduplication cannot silently serve stale bytes.
        SyncFileType::Epub => record.files.contains_key(&SyncFileType::Epub),
        SyncFileType::Cover => record.files.contains_key(&SyncFileType::Cover),
    };
    if needs_versioning {
        versioned_upload_name(source, &nfc_name)
    } else {
        nfc_name
    }
}

async fn upload_file(key: &str, file_type: SyncFileType, listing: &Listing) -> SyncResult<()> {
    let Some(record) = store().state().books.get(key).cloned() else {
        return Ok(());
    };
    if !record.needs_upload(file_type) {
        return Ok(());
    }
    let Some(&source) = record.sources.get(&file_type) else {
        return Ok(());
    };
    let url = store().source_url(key, file_type);
    let Some(url) = url else {
        if store().publish_file(key, file_type, None, source, record.generation)? {
            listing.published.store(true, Ordering::SeqCst);
        }
        return Ok(());
    };
    let file_name = url
        .file_name()
        .ok_or_else(|| SyncError::Other(format!("Missing filename for {}", url.display())))?
        .to_string_lossy();
    let name = upload_name(&record, file_type, source, &file_name);

    let total = std::fs::metadata(&url)?.len();
    let meter = begin(key, file_type, Direction::Upload, total);
    let uploaded = listing
        .upload(
            key,
            record.generation,
            &name,
            &url,
            &meter,
            file_type == SyncFileType::Epub,
        )
        .await;
    end(key, &uploaded);
    uploaded?;
    task::check_cancellation()?;
    if store().publish_file(key, file_type, Some(name), source, record.generation)? {
        listing.published.store(true, Ordering::SeqCst);
    }
    Ok(())
}

struct StagedDownload(std::path::PathBuf);

impl Drop for StagedDownload {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn download_file(
    key: &str,
    file_type: SyncFileType,
    on_progress: &(dyn Fn(f64) + Sync),
    listing: &Listing,
) -> SyncResult<()> {
    let (record, name) = {
        let mut store = store();
        let Some(record) = store.state().books.get(key) else {
            return Ok(());
        };
        if !record.needs_download(file_type) {
            return Ok(());
        }
        let Some(reference) = record.files.get(&file_type) else {
            return Ok(());
        };
        let Some(name) = &reference.value else {
            let reference = reference.clone();
            let original = record.clone();
            return store.apply_downloaded_file(
                key,
                file_type,
                None,
                &reference,
                Some(&original),
                None,
            );
        };
        (record.clone(), name.clone())
    };
    let Some(reference) = record.files.get(&file_type) else {
        return Ok(());
    };
    let root = SyncStorage::book_directory(key, record.deleted);

    if record.deleted
        && statistics::load_folder_checked(app(), key)?
            .values()
            .all(|change| change.value.is_none())
    {
        return Ok(());
    }

    let Some(file) = listing.find(key, record.generation, &name).await? else {
        return Err(GoogleDriveError::Api(format!("{name} is missing from Google Drive.")).into());
    };
    let size = file
        .size
        .as_ref()
        .and_then(|size| size.parse::<u64>().ok())
        .unwrap_or(0);
    let meter = begin(key, file_type, Direction::Download, size);
    let progress = |fraction: f64| {
        meter.set((fraction * size as f64) as u64);
        on_progress(fraction);
    };
    let downloaded = drive::download(&file, &progress).await;
    end(key, &downloaded);
    let data = downloaded?;
    let temporary = library::app_dir(app()).join(format!(".download-{}", uuid::Uuid::new_v4()));
    tokio::fs::write(&temporary, data).await.inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })?;
    let staged = StagedDownload(temporary);
    task::check_cancellation()?;

    let file_name = if file_type == SyncFileType::Sasayaki {
        SASAYAKI_MATCH.to_string()
    } else {
        name
    };
    let destination = root.join(&file_name);

    // Parse & validate EPUB in temp staging BEFORE touching the book directory or taking lock.
    let parsed_epub = if file_type == SyncFileType::Epub {
        let staged_path = staged.0.clone();
        let (info, lang) = tauri::async_runtime::spawn_blocking(move || {
            let epub = rbook::Epub::open(&staged_path)
                .map_err(|error| format!("Downloaded EPUB is unreadable: {error}"))?;
            let info = library::process_book(&epub);
            let lang = library::language_from_epub(&epub);
            Ok::<_, String>((info, lang))
        })
        .await
        .map_err(|error| SyncError::Other(error.to_string()))?
        .map_err(SyncError::Other)?;
        Some((info, lang))
    } else {
        None
    };

    let relative = format!(
        "Books/{}{}/{}",
        if record.deleted {
            "statistics_archive/"
        } else {
            ""
        },
        root.file_name().unwrap().to_string_lossy(),
        file_name
    );

    // Atomically verify version, commit file + bookinfo + bookmark + metadata under a single lock.
    let mut store = store();
    if !store
        .state()
        .books
        .get(key)
        .is_some_and(|current| current.can_apply_download(&record, file_type))
    {
        return Ok(());
    }
    std::fs::create_dir_all(&root)?;
    library::rename_retrying(&staged.0, &destination)?;
    let detected_language = if let Some((info, lang)) = parsed_epub {
        library::apply_book_info(&info, &root).map_err(SyncError::Other)?;
        lang
    } else {
        None
    };
    store.apply_downloaded_file(
        key,
        file_type,
        Some(&relative),
        reference,
        Some(&record),
        detected_language.as_deref(),
    )
}

async fn cleanup_files(key: &str, listing: &Listing) -> SyncResult<()> {
    let generations: Vec<i64> = store()
        .state()
        .books
        .get(key)
        .map(|record| record.cleanup.iter().copied().collect())
        .unwrap_or_default();
    for generation in generations {
        if store()
            .state()
            .books
            .get(key)
            .is_none_or(|record| record.pending)
        {
            return Ok(());
        }

        let files = drive::children(&state_folder(), Some(&format!("{key}.json"))).await?;
        let remote = read_state(&files, SyncBook::merge).await?;
        store().merge_book(key, remote.as_ref())?;

        let Some(book) = store().load_book(key, remote.as_ref())? else {
            return Ok(());
        };
        if book.has_changes(remote.as_ref()) {
            return store().mark_pending(key);
        }

        let folder = listing.folder(key, generation).await?;

        let mut recent = false;
        if let Some(folder) = &folder {
            if generation < book.generation {
                client::trash_file(folder).await?;
                listing.forget(key, generation);
                task::check_cancellation()?;
            } else {
                let files = drive::children(folder, None).await?;

                for file in files.iter().filter(|file| !file.is_folder()) {
                    let Some(current) = store().state().books.get(key).cloned() else {
                        return Ok(());
                    };
                    let current_cover = current
                        .files
                        .get(&SyncFileType::Cover)
                        .and_then(|published| published.value.as_ref());
                    if Some(&file.name) == current_cover {
                        continue;
                    }
                    let referenced = [SyncFileType::Epub, SyncFileType::Sasayaki]
                        .iter()
                        .filter_map(|file_type| current.files.get(file_type))
                        .any(|published| published.value.as_ref() == Some(&file.name));
                    if !current.deleted && referenced {
                        continue;
                    }
                    if file.is_recent() {
                        recent = true;
                        continue;
                    }

                    drive::trash(file).await?;
                    task::check_cancellation()?;
                }
            }
        }
        if recent {
            continue;
        }

        store().finish_cleanup(key, generation)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::model::Timestamped;

    #[test]
    fn upload_name_versions_after_removal_and_cover_replacement() {
        let mut record = SyncRecord::new(1, false);
        assert_eq!(
            upload_name(&record, SyncFileType::Epub, 1000, "novel.epub"),
            "novel.epub"
        );
        assert_eq!(
            upload_name(&record, SyncFileType::Cover, 1000, "cover.jpg"),
            "cover.jpg"
        );
        assert_eq!(
            upload_name(&record, SyncFileType::Sasayaki, 1000, "sasayaki_match.json"),
            "1000-sasayaki_match.json"
        );

        // EPUB removal tombstone -> re-import must version filename
        record.files.insert(
            SyncFileType::Epub,
            Timestamped {
                modified: 1000,
                value: None,
            },
        );
        assert_eq!(
            upload_name(&record, SyncFileType::Epub, 2000, "novel.epub"),
            "2000-novel.epub"
        );

        // Cover replacement -> must version filename even if local filename is identical
        record.files.insert(
            SyncFileType::Cover,
            Timestamped {
                modified: 1000,
                value: Some("cover.jpg".to_string()),
            },
        );
        assert_eq!(
            upload_name(&record, SyncFileType::Cover, 3000, "cover.jpg"),
            "3000-cover.jpg"
        );

        // Long UTF-8 CJK filename stays within 255 UTF-8 bytes and preserves .epub
        let long_cjk = format!("{}.epub", "あ".repeat(120));
        let versioned = upload_name(&record, SyncFileType::Epub, 1735689600000, &long_cjk);
        assert!(versioned.len() <= MAX_PATH_COMPONENT_UTF8_BYTES);
        assert!(versioned.ends_with(".epub"));
        assert!(versioned.starts_with("1735689600000-"));
    }
}
