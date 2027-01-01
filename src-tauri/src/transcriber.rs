use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::AppHandle;
use tauri::ipc::Channel;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::sasayaki::{self, SasayakiToken};
use crate::{aligner, english_aligner, library, report};

#[cfg(target_os = "macos")]
#[path = "transcriber/macos.rs"]
mod backend;
#[cfg(windows)]
#[path = "transcriber/nakuru.rs"]
mod backend;

mod sounds;
mod transcript;
pub mod verdandi;

use crate::sync::storage::SASAYAKI_TRANSCRIPT as TRANSCRIPT_FILE;
use transcript::{Part, Transcript};
use verdandi::{ENGLISH_TRANSCRIPT_FILE, EnglishTranscript};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TranscriptionEngine {
    Nakuru,
    Verdandi,
}

impl TranscriptionEngine {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nakuru => "nakuru",
            Self::Verdandi => "verdandi",
        }
    }
}

fn recommended_engine_for_book(app: &AppHandle, id: Option<&str>) -> TranscriptionEngine {
    #[cfg(windows)]
    {
        if let Some(id) = id
            && let Some(dir) = library::book_dir(app, id)
            && let Some(meta) = library::load_metadata_at(&dir)
        {
            let title = library::display_title(&meta);
            if report::guess_book_language(&title, meta.book_language.as_deref()) == "en" {
                return TranscriptionEngine::Verdandi;
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (app, id);
    TranscriptionEngine::Nakuru
}

fn resolve_engine(
    app: &AppHandle,
    id: Option<&str>,
    requested: Option<&str>,
) -> TranscriptionEngine {
    #[cfg(windows)]
    {
        match requested.map(str::trim) {
            Some("verdandi") => return TranscriptionEngine::Verdandi,
            Some("nakuru") => return TranscriptionEngine::Nakuru,
            _ => {}
        }
    }
    #[cfg(not(windows))]
    let _ = requested;
    recommended_engine_for_book(app, id)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriberStatus {
    pub status: &'static str,
    pub resolved_engine: &'static str,
    pub recommended_engine: &'static str,
    pub isa: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptProgress {
    through: f64,
    duration: f64,
    audio_name: Option<String>,
    audio_path: Option<String>,
    engine: &'static str,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum Progress {
    Downloading {
        fraction: f64,
    },
    Transcribing {
        through: f64,
        duration: f64,
        remaining: Option<f64>,
    },
    Rechecking {
        done: usize,
        total: usize,
        remaining: Option<f64>,
    },
    Aligning,
}

enum Event {
    Download(f64),
    Tokens(Vec<SasayakiToken>, f64),
    Finish(Option<String>),
}

type Events = mpsc::UnboundedSender<Event>;

static RUNNING: Mutex<Option<CancellationToken>> = Mutex::new(None);

struct Job;

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(cancel) = RUNNING.lock().unwrap().take() {
            cancel.cancel();
        }
    }
}

#[tauri::command]
pub async fn sasayaki_transcriber_status(
    app: AppHandle,
    id: Option<String>,
    engine: Option<String>,
) -> TranscriberStatus {
    let recommended = recommended_engine_for_book(&app, id.as_deref());
    let resolved = resolve_engine(&app, id.as_deref(), engine.as_deref());
    let status = match resolved {
        TranscriptionEngine::Verdandi => verdandi::status(),
        TranscriptionEngine::Nakuru => backend::status(app).await,
    };
    let isa = match resolved {
        TranscriptionEngine::Verdandi => verdandi::isa_name(),
        TranscriptionEngine::Nakuru => "",
    };
    TranscriberStatus {
        status,
        resolved_engine: resolved.as_str(),
        recommended_engine: recommended.as_str(),
        isa,
    }
}

#[tauri::command(async)]
pub fn sasayaki_load_transcript(
    app: AppHandle,
    id: String,
    engine: Option<String>,
) -> Option<TranscriptProgress> {
    let root = library::book_dir(&app, &id)?;
    let resolved = resolve_engine(&app, Some(&id), engine.as_deref());
    match resolved {
        TranscriptionEngine::Verdandi => {
            let saved = EnglishTranscript::load(&root.join(ENGLISH_TRANSCRIPT_FILE))?;
            let audio_path = saved.audio_path.filter(|path| Path::new(path).is_file());
            Some(TranscriptProgress {
                through: saved.through,
                duration: saved.duration,
                audio_name: saved.audio_name,
                audio_path,
                engine: resolved.as_str(),
            })
        }
        TranscriptionEngine::Nakuru => {
            let saved = Transcript::load(&root.join(TRANSCRIPT_FILE))?;
            let audio_path = saved.audio_path.filter(|path| Path::new(path).is_file());
            Some(TranscriptProgress {
                through: saved.through,
                duration: saved.duration,
                audio_name: saved.audio_name,
                audio_path,
                engine: resolved.as_str(),
            })
        }
    }
}

#[tauri::command(async)]
pub fn sasayaki_transcript_matches_audio(
    app: AppHandle,
    id: String,
    path: String,
    engine: Option<String>,
) -> bool {
    let Some(root) = library::book_dir(&app, &id) else {
        return false;
    };
    match resolve_engine(&app, Some(&id), engine.as_deref()) {
        TranscriptionEngine::Verdandi => {
            let Some(saved) = EnglishTranscript::load(&root.join(ENGLISH_TRANSCRIPT_FILE)) else {
                return false;
            };
            saved.matches_audio_file(path.as_ref())
        }
        TranscriptionEngine::Nakuru => {
            let Some(saved) = Transcript::load(&root.join(TRANSCRIPT_FILE)) else {
                return false;
            };
            saved.matches_audio_file(path.as_ref())
        }
    }
}

#[tauri::command]
pub fn sasayaki_clear_transcript(
    app: AppHandle,
    id: String,
    engine: Option<String>,
) -> Result<(), String> {
    let root = library::book_dir(&app, &id).ok_or_else(|| format!("Book {id} was not found"))?;
    match resolve_engine(&app, Some(&id), engine.as_deref()) {
        TranscriptionEngine::Verdandi => library::delete(&root.join(ENGLISH_TRANSCRIPT_FILE)),
        TranscriptionEngine::Nakuru => library::delete(&root.join(TRANSCRIPT_FILE)),
    }
}

#[tauri::command]
pub fn sasayaki_pause_transcription() {
    if let Some(cancel) = RUNNING.lock().unwrap().as_ref() {
        cancel.cancel();
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn sasayaki_transcribe(
    app: AppHandle,
    id: String,
    path: String,
    performance: i32,
    force_restart: Option<bool>,
    engine: Option<String>,
    on_progress: Channel<Progress>,
) -> Result<(), String> {
    let cancel = CancellationToken::new();
    {
        let mut running = RUNNING.lock().unwrap();
        if running.is_some() {
            return Ok(());
        }
        *running = Some(cancel.clone());
    }
    let _job = Job;
    let resolved = resolve_engine(&app, Some(&id), engine.as_deref());
    if resolved == TranscriptionEngine::Verdandi {
        #[cfg(windows)]
        return transcribe_english(
            app,
            id,
            path,
            performance,
            force_restart == Some(true),
            on_progress,
            cancel,
        )
        .await;
        #[cfg(not(windows))]
        return Err("Verdandi English transcription is currently supported on Windows.".into());
    }

    transcribe_nakuru(
        app,
        id,
        path,
        performance,
        force_restart == Some(true),
        on_progress,
        cancel,
    )
    .await
}

#[cfg(windows)]
async fn transcribe_english(
    app: AppHandle,
    id: String,
    path: String,
    performance: i32,
    force_restart: bool,
    on_progress: Channel<Progress>,
    cancel: CancellationToken,
) -> Result<(), String> {
    let root = library::book_dir(&app, &id).ok_or_else(|| format!("Book {id} was not found"))?;
    let progress = |p: Progress| {
        on_progress.send(p).ok();
    };
    let audio_path = PathBuf::from(&path);
    let mime = sasayaki::audio_mime(&audio_path);
    let duration = crate::pcm::with_media_foundation(|| {
        crate::pcm::MonoReader::duration(&audio_path, mime)
    })
    .map_err(|e| format!("Could not read audio duration: {e}"))?;
    if !duration.is_finite() || duration <= 0.0 {
        return Err("Audio duration is invalid".into());
    }

    let transcript_path = root.join(ENGLISH_TRANSCRIPT_FILE);
    let mut transcript = if force_restart {
        EnglishTranscript::open_fresh(duration, &audio_path)?
    } else {
        EnglishTranscript::open(&transcript_path, duration, &audio_path)?
    };

    progress(Progress::Transcribing {
        through: transcript.through,
        duration,
        remaining: None,
    });

    let model_root = verdandi::model_dir(&app)?;
    let pack_path = verdandi::install_model_into(
        model_root,
        |fraction| {
            on_progress.send(Progress::Downloading { fraction }).ok();
        },
        &cancel,
    )
    .await?;
    if cancel.is_cancelled() {
        return Ok(());
    }

    let model = tauri::async_runtime::spawn_blocking(move || verdandi::VerdandiModel::open(&pack_path))
        .await
        .map_err(|e| e.to_string())??;

    if !transcript.is_complete() {
        let start_through = transcript.through;
        let from_sample = transcript.resume_sample;
        let init_floor = transcript.vad_noise_floor_db;
        let audio_for_job = audio_path.clone();
        let transcript_path_for_job = transcript_path.clone();
        let cancel_for_job = cancel.clone();
        let progress_channel = on_progress.clone();
        let model_for_job = std::sync::Arc::clone(&model);

        transcript = tauri::async_runtime::spawn_blocking(move || {
            let mut transcript = transcript;
            let mut pending_segments = Vec::new();
            let mut latest_resume = from_sample;
            let mut latest_through = start_through;
            let mut latest_floor = init_floor;
            let mut first_batch_at: Option<Instant> = None;
            let mut last_ui_emit = Instant::now() - Duration::from_secs(1);
            let mut last_persist = Instant::now();
            let mut saw_any_progress = false;
            let mut persist_failed = false;

            let res = verdandi::transcribe_file(
                model_for_job,
                &audio_for_job,
                duration,
                from_sample,
                init_floor,
                performance,
                &cancel_for_job,
                |batch| {
                    saw_any_progress = true;
                    if batch.resume_sample >= latest_resume {
                        latest_resume = batch.resume_sample;
                    }
                    latest_through = latest_through.max(batch.through_seconds.min(duration));
                    if batch.vad_noise_floor_db.is_some() {
                        latest_floor = batch.vad_noise_floor_db;
                    }
                    pending_segments.extend(batch.segments);

                    let elapsed = first_batch_at
                        .get_or_insert_with(Instant::now)
                        .elapsed()
                        .as_secs_f64();
                    let processed = latest_through - start_through;
                    let remaining = (elapsed > 3.0 && processed > 15.0)
                        .then(|| (duration - latest_through).max(0.0) * elapsed / processed);

                    if last_ui_emit.elapsed() >= Duration::from_millis(250)
                        || latest_through >= duration
                    {
                        last_ui_emit = Instant::now();
                        progress_channel
                            .send(Progress::Transcribing {
                                through: latest_through,
                                duration,
                                remaining,
                            })
                            .ok();
                    }

                    let has_words_in_pending = pending_segments
                        .iter()
                        .any(verdandi::EnglishTranscribedSegment::has_words);
                    let can_persist = transcript.has_recognized_words() || has_words_in_pending;
                    if can_persist && last_persist.elapsed() >= Duration::from_secs(15) {
                        last_persist = Instant::now();
                        if let Err(err) = transcript.append_batch(
                            &transcript_path_for_job,
                            latest_resume,
                            latest_through,
                            latest_floor,
                            &pending_segments,
                        ) {
                            persist_failed = true;
                            return Err(err);
                        }
                        pending_segments.clear();
                    }
                    Ok(())
                },
            );

            let has_words_in_pending = pending_segments
                .iter()
                .any(verdandi::EnglishTranscribedSegment::has_words);
            if res.is_ok() && !cancel_for_job.is_cancelled() {
                latest_through = duration;
            }
            // Only flush trailing checkpoint when persistence itself has not failed and
            // we actually have uncommitted data to commit without advancing past lost segments.
            if !persist_failed
                && saw_any_progress
                && (transcript.has_recognized_words() || has_words_in_pending)
                && (!pending_segments.is_empty()
                    || latest_resume > transcript.resume_sample
                    || latest_through > transcript.through)
            {
                let flush_res = transcript.append_batch(
                    &transcript_path_for_job,
                    latest_resume,
                    latest_through,
                    latest_floor,
                    &pending_segments,
                );
                if flush_res.is_ok() {
                    pending_segments.clear();
                } else if res.is_ok() {
                    flush_res?;
                }
            }
            res?;
            Ok::<_, String>(transcript)
        })
        .await
        .map_err(|e| e.to_string())??;
    }

    let was_paused = cancel.is_cancelled();
    if !transcript.has_recognized_words() {
        if was_paused {
            return Ok(());
        }
        return Err(sasayaki::NO_MATCH.into());
    }

    let complete = transcript.is_complete() && !was_paused;
    progress(Progress::Aligning);

    let app_for_align = app.clone();
    let id_for_align = id.clone();
    let audio_for_align = audio_path.clone();
    // On pause, align the already-saved partial segments with a fresh non-cancelled token
    // (without acoustic gap refinement) so pause saves a clean partial preview instead of failing.
    let align_cancel = if was_paused {
        CancellationToken::new()
    } else {
        cancel.clone()
    };
    let progress_for_align = on_progress.clone();

    let mut result = tauri::async_runtime::spawn_blocking(move || {
        let aligner = english_aligner::EnglishAligner::from_app(
            &app_for_align,
            &id_for_align,
            &align_cancel,
        )?;
        let refiner = complete.then(|| english_aligner::LocalAcousticRefiner {
            model,
            audio_path: &audio_for_align,
            on_progress: Some(Box::new(move |done, total, remaining| {
                progress_for_align
                    .send(Progress::Rechecking {
                        done,
                        total,
                        remaining,
                    })
                    .ok();
            })),
        });
        let matched = aligner.align(
            &transcript.segments,
            complete,
            refiner.as_ref(),
            &align_cancel,
        );
        Ok::<_, String>(matched)
    })
    .await
    .map_err(|e| e.to_string())??;

    if was_paused && result.matches.is_empty() {
        return Ok(());
    }
    progress(Progress::Aligning);
    result.partial = !complete || was_paused;
    sasayaki::publish_match(&root, &result, Some(path))
}

async fn transcribe_nakuru(
    app: AppHandle,
    id: String,
    path: String,
    performance: i32,
    force_restart: bool,
    on_progress: Channel<Progress>,
    cancel: CancellationToken,
) -> Result<(), String> {
    let root = library::book_dir(&app, &id).ok_or_else(|| format!("Book {id} was not found"))?;
    let progress = |progress: Progress| on_progress.send(progress).ok();
    let audio = backend::prepare(&path)?;
    let duration = audio.duration;

    let transcript_path = root.join(TRANSCRIPT_FILE);
    let mut transcript = if force_restart {
        Transcript::open_fresh(duration, path.as_ref())?
    } else {
        Transcript::open(&transcript_path, duration, path.as_ref())?
    };

    progress(Progress::Transcribing {
        through: transcript.through,
        duration,
        remaining: None,
    });
    if !transcript.is_complete() {
        let (sender, mut events) = mpsc::unbounded_channel();
        let audio = audio.clone();
        backend::start(
            &app,
            audio,
            transcript.through,
            performance,
            sender,
            cancel.clone(),
        )?;
        let mut unsaved = Vec::new();
        let mut through = transcript.through;

        let start = transcript.through;
        let mut first_result = None;
        let mut last_persist = Instant::now();
        let mut error = None;
        let mut finished = false;
        while let Some(event) = events.recv().await {
            match event {
                Event::Download(fraction) => {
                    progress(Progress::Downloading { fraction });
                }
                Event::Tokens(tokens, end) => {
                    unsaved.extend(tokens);
                    through = end;
                    let elapsed = first_result
                        .get_or_insert_with(Instant::now)
                        .elapsed()
                        .as_secs_f64();
                    let processed = through - start;
                    let remaining = (elapsed > 3.0 && processed > 30.0)
                        .then(|| (duration - through) * elapsed / processed);
                    progress(Progress::Transcribing {
                        through,
                        duration,
                        remaining,
                    });
                    if through > transcript.through
                        && last_persist.elapsed() > Duration::from_secs(15)
                    {
                        last_persist = Instant::now();
                        transcript.append(
                            &transcript_path,
                            Part::new(transcript.through, through, &unsaved, false),
                        )?;
                        unsaved.clear();
                    }
                }
                Event::Finish(result) => {
                    finished = true;
                    error = result;
                }
            }
        }
        if !finished && error.is_none() && !cancel.is_cancelled() {
            error = Some("Transcription task stopped unexpectedly".into());
        }
        if finished && error.is_none() && !cancel.is_cancelled() {
            through = duration;
        }
        if through > transcript.through || !unsaved.is_empty() {
            transcript.append(
                &transcript_path,
                Part::new(transcript.through, through, &unsaved, false),
            )?;
        }
        if let Some(error) = error {
            return Err(error);
        }
    }

    let tokens = transcript.main_tokens();
    if tokens.is_empty() {
        if cancel.is_cancelled() {
            return Ok(());
        }
        return Err(sasayaki::NO_MATCH.into());
    }

    progress(Progress::Aligning);
    let book = app.clone();
    let measuring = cancel.clone();
    let audio_path = path.clone();
    let (source, transcript, mut tokens, mut result) =
        tauri::async_runtime::spawn_blocking(move || {
            let source = sasayaki::build_source(&book, &id)?;
            if transcript.is_complete()
                && transcript.sounds.is_none()
                && let Some(ranges) = sounds::measure(path.as_ref(), duration, &measuring)
            {
                transcript.save_sounds(&transcript_path, ranges)?;
            }
            let result = aligner::align(
                &source,
                &tokens,
                transcript.sounds.as_deref().unwrap_or_default(),
            );
            Ok::<_, String>((source, transcript, tokens, result))
        })
        .await
        .unwrap()?;

    let complete = transcript.is_complete();
    if complete {
        let mut transcript = transcript;
        let gaps = aligner::rechecks(&source, &result.matches);
        let total = gaps.len();
        let unchecked: Vec<_> = gaps
            .into_iter()
            .filter(|(range, _)| {
                !transcript
                    .rechecks()
                    .any(|p| p.from == range.start && p.to == range.end)
            })
            .collect();
        let started = Instant::now();
        for (index, (range, text)) in unchecked.iter().enumerate() {
            if cancel.is_cancelled() {
                break;
            }
            let left = unchecked.len() - index;
            progress(Progress::Rechecking {
                done: total - left,
                total,
                remaining: (index > 0)
                    .then(|| started.elapsed().as_secs_f64() / index as f64 * left as f64),
            });
            let heard = recheck(&app, audio.clone(), range, performance, &cancel).await?;
            if cancel.is_cancelled() {
                break;
            }
            let original: Vec<_> = tokens
                .iter()
                .filter(|t| t.start >= range.start && t.end <= range.end)
                .cloned()
                .collect();
            let text = &source.text[text.clone()];
            let better = aligner::exact_count(&heard, text) > aligner::exact_count(&original, text);
            let part = Part::new(
                range.start,
                range.end,
                if better { &heard } else { &[] },
                true,
            );
            transcript.append(&root.join(TRANSCRIPT_FILE), part)?;
        }
        progress(Progress::Aligning);
        result = tauri::async_runtime::spawn_blocking(move || {
            let sounds = transcript.sounds.as_deref().unwrap_or_default();
            if transcript.rechecks().next().is_some() {
                transcript.apply_rechecks(&mut tokens);
                result = aligner::align(&source, &tokens, sounds);
            }
            aligner::fill_gaps(&mut result, &source, &tokens, sounds);
            result
        })
        .await
        .unwrap();
    }
    result.partial = !complete || cancel.is_cancelled();
    sasayaki::publish_match(&root, &result, Some(audio_path))
}

async fn recheck(
    app: &AppHandle,
    mut audio: backend::Audio,
    range: &std::ops::Range<f64>,
    performance: i32,
    cancel: &CancellationToken,
) -> Result<Vec<SasayakiToken>, String> {
    let (sender, mut events) = mpsc::unbounded_channel();
    let job = cancel.child_token();
    audio.end = range.end + 3.0;
    backend::start(
        app,
        audio,
        (range.start - 3.0).max(0.0),
        performance,
        sender,
        job.clone(),
    )?;
    let _guard = job.drop_guard();
    let mut heard = Vec::new();
    let mut finished = false;
    while let Some(event) = events.recv().await {
        match event {
            Event::Tokens(tokens, _) => heard.extend(
                tokens
                    .into_iter()
                    .filter(|t| t.start >= range.start && t.end <= range.end),
            ),
            Event::Finish(Some(error)) if !cancel.is_cancelled() => return Err(error),
            Event::Finish(_) => finished = true,
            _ => {}
        }
    }
    if !finished && !cancel.is_cancelled() {
        return Err("Recheck task stopped unexpectedly".into());
    }
    Ok(heard)
}
