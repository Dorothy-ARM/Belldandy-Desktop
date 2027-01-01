use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, CString, c_char};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};
use tokio_util::sync::CancellationToken;

use crate::library;
use crate::sync::storage::write_atomic;

pub const MODEL_ID: &str = "verdandi-en-zipfa-v1-q8";
pub const PACK_FILE: &str = "verdandi-en-v1-q8.pack";
const MODEL_URL: &str =
    "https://github.com/Dorothy-ARM/Belldandy/releases/download/verdandi-models-v1/verdandi-en-v1-q8.pack";
const MODEL_BYTES: u64 = 10_898_176;
const MODEL_SHA256: &str = "cdfafb9fbd5caa005b32be9b1b5c8ef968ec931faf7a38e37f52c4ef93b7f863";

pub const SAMPLE_RATE: usize = 16_000;
pub const VAD_WINDOW_SAMPLES: usize = 512;
pub const FRAME_SHIFT_MS: i64 = 20;
pub const TIME_OFFSET_MS: i64 = 30;
pub const FBANK_FRAME_LENGTH: usize = 400;
pub const FBANK_FRAME_SHIFT: usize = 160;
pub const MIN_PCM_SAMPLES: usize = FBANK_FRAME_LENGTH + 8 * FBANK_FRAME_SHIFT;
pub const MAX_VERDANDI_SEGMENT_MS: i64 = 15_000;
const FORCE_SPLIT_LOOKBACK_MS: i64 = 5_000;
const SILENCE_PROGRESS_STEP_SAMPLES: u64 = 5 * SAMPLE_RATE as u64;
const SPACE_PIECE: &str = "\u{2581}";

pub const ENGLISH_TRANSCRIPT_FILE: &str = "sasayaki_transcript_en.json";

#[repr(C)]
struct VerdandiHandle {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn verdandi_isa_name() -> *const c_char;
    #[cfg(test)]
    fn verdandi_verify_simd_parity() -> i32;
    fn verdandi_error() -> *const c_char;
    fn verdandi_create(pack_path: *const c_char) -> *mut VerdandiHandle;
    fn verdandi_destroy(handle: *mut VerdandiHandle);
    fn verdandi_vocab_size(handle: *const VerdandiHandle) -> i32;
    fn verdandi_token(handle: *const VerdandiHandle, token_id: i32) -> *const c_char;
    #[cfg(all(test, windows))]
    fn verdandi_is_quantized(handle: *const VerdandiHandle) -> i32;
    fn verdandi_output_frames(num_fbank_frames: i32) -> i32;
    fn verdandi_encode_pcm(
        handle: *const VerdandiHandle,
        pcm: *const f32,
        num_samples: i32,
        out_log_probs: *mut f32,
        max_out_frames: i32,
    ) -> i32;
    fn verdandi_ctc_force_align(
        log_probs: *const f32,
        num_frames: i32,
        vocab_size: i32,
        tokens: *const i32,
        num_tokens: i32,
        blank_id: i32,
        out_start_frame: *mut i32,
        out_end_frame: *mut i32,
        out_llr: *mut f32,
    ) -> i32;
}

fn last_native_error() -> String {
    let ptr = unsafe { verdandi_error() };
    if ptr.is_null() {
        "unknown Verdandi native error".to_string()
    } else {
        let msg = unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        if msg.trim().is_empty() {
            "unknown Verdandi native error".to_string()
        } else {
            msg
        }
    }
}

pub fn isa_name() -> &'static str {
    let ptr = unsafe { verdandi_isa_name() };
    if ptr.is_null() {
        "scalar"
    } else {
        unsafe { CStr::from_ptr(ptr) }
            .to_str()
            .unwrap_or("scalar")
    }
}

/// Verdandi compiles for all x86_64 (AVX2+FMA with runtime scalar fallback) and aarch64 (NEON) CPUs.
pub fn status() -> &'static str {
    "available"
}

pub struct VerdandiModel {
    handle: *mut VerdandiHandle,
    vocab: Vec<String>,
}

// SAFETY: `verdandi_handle` stores read-only mmap weights plus an internally synchronized scratch
// pool; `verdandi_encode_pcm` and metadata getters are explicitly documented as thread-safe.
unsafe impl Send for VerdandiModel {}
unsafe impl Sync for VerdandiModel {}

impl Drop for VerdandiModel {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { verdandi_destroy(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

#[derive(Clone, Debug)]
pub struct VerdandiForceAlignResult {
    pub start_frames: Vec<i32>,
    pub end_frames: Vec<i32>,
    pub llr: Vec<f32>,
}

impl VerdandiModel {
    pub fn open(pack_path: &Path) -> Result<Arc<Self>, String> {
        if !pack_path.is_file() {
            return Err(format!("Missing Verdandi pack file: {}", pack_path.display()));
        }
        let path_str = pack_path
            .to_str()
            .ok_or_else(|| format!("Invalid UTF-8 path: {}", pack_path.display()))?;
        let c_path = CString::new(path_str).map_err(|e| e.to_string())?;
        let handle = unsafe { verdandi_create(c_path.as_ptr()) };
        if handle.is_null() {
            return Err(format!(
                "Failed to load Verdandi pack: {}",
                last_native_error()
            ));
        }
        let vocab_size = unsafe { verdandi_vocab_size(handle) };
        if vocab_size <= 1 {
            unsafe { verdandi_destroy(handle) };
            return Err(format!("Invalid Verdandi vocabulary size: {vocab_size}"));
        }
        let mut vocab = Vec::with_capacity(vocab_size as usize);
        for id in 0..vocab_size {
            let tok_ptr = unsafe { verdandi_token(handle, id) };
            let piece = if tok_ptr.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(tok_ptr) }
                    .to_string_lossy()
                    .into_owned()
            };
            vocab.push(piece);
        }
        Ok(Arc::new(Self { handle, vocab }))
    }

    pub fn vocab_size(&self) -> usize {
        self.vocab.len()
    }

    #[cfg(all(test, windows))]
    pub fn is_quantized(&self) -> bool {
        unsafe { verdandi_is_quantized(self.handle) != 0 }
    }

    pub fn encode_pcm_to_log_probs(&self, pcm: &[f32]) -> Result<Option<(Vec<f32>, usize)>, String> {
        if pcm.len() < MIN_PCM_SAMPLES {
            return Ok(None);
        }
        let num_fbank_frames = 1 + (pcm.len() - FBANK_FRAME_LENGTH) / FBANK_FRAME_SHIFT;
        let expected_out = unsafe { verdandi_output_frames(num_fbank_frames as i32) };
        if expected_out <= 0 {
            return Ok(None);
        }
        let vocab_size = self.vocab.len();
        let mut log_probs = vec![0.0f32; expected_out as usize * vocab_size];
        let actual_out = unsafe {
            verdandi_encode_pcm(
                self.handle,
                pcm.as_ptr(),
                pcm.len() as i32,
                log_probs.as_mut_ptr(),
                expected_out,
            )
        };
        if actual_out < 0 {
            return Err(format!("Verdandi encode failed: {}", last_native_error()));
        }
        if actual_out == 0 {
            return Ok(None);
        }
        log_probs.truncate(actual_out as usize * vocab_size);
        Ok(Some((log_probs, actual_out as usize)))
    }

    pub fn decode_segment(
        &self,
        segment: &EnglishSpeechSegment,
    ) -> Result<EnglishDecodedSegment, String> {
        let Some((log_probs, num_frames)) = self.encode_pcm_to_log_probs(&segment.samples)? else {
            return Ok(EnglishDecodedSegment::default());
        };
        Ok(decode_ctc_log_probs_to_words(
            &log_probs,
            num_frames,
            &self.vocab,
            FRAME_SHIFT_MS,
            TIME_OFFSET_MS,
            0,
        ))
    }

    pub fn token_ids(&self, text: &str) -> Option<Vec<i32>> {
        let mut out = Vec::with_capacity(text.len());
        for ch in text.chars() {
            let mut buf = [0u8; 4];
            let piece = ch.encode_utf8(&mut buf);
            let id = self
                .vocab
                .iter()
                .position(|tok| tok == piece || (piece == " " && tok == SPACE_PIECE))?;
            if id == 0 {
                return None;
            }
            out.push(id as i32);
        }
        Some(out)
    }

    pub fn force_align(
        &self,
        log_probs: &[f32],
        num_frames: usize,
        tokens: &[i32],
        blank_id: i32,
    ) -> Option<VerdandiForceAlignResult> {
        if num_frames == 0 || tokens.is_empty() {
            return None;
        }
        let required = num_frames.checked_mul(self.vocab.len())?;
        if log_probs.len() < required {
            return None;
        }
        let mut start_frames = vec![0i32; tokens.len()];
        let mut end_frames = vec![0i32; tokens.len()];
        let mut llr = vec![0.0f32; tokens.len()];
        let ok = unsafe {
            verdandi_ctc_force_align(
                log_probs.as_ptr(),
                num_frames as i32,
                self.vocab.len() as i32,
                tokens.as_ptr(),
                tokens.len() as i32,
                blank_id,
                start_frames.as_mut_ptr(),
                end_frames.as_mut_ptr(),
                llr.as_mut_ptr(),
            )
        };
        if ok != 1 {
            return None;
        }
        Some(VerdandiForceAlignResult {
            start_frames,
            end_frames,
            llr,
        })
    }
}

#[derive(Clone, Debug)]
pub struct EnglishSpeechSegment {
    pub start_sample: u64,
    pub samples: Vec<f32>,
    pub raw_start_ms: i64,
    pub raw_end_ms: i64,
}

impl EnglishSpeechSegment {
    pub fn end_sample(&self) -> u64 {
        self.start_sample + self.samples.len() as u64
    }

    pub fn start_ms(&self) -> i64 {
        (self.start_sample * 1000 / SAMPLE_RATE as u64) as i64
    }

    pub fn end_ms(&self) -> i64 {
        (self.end_sample() * 1000 / SAMPLE_RATE as u64) as i64
    }
}

#[derive(Clone, Debug, Default)]
pub struct EnglishDecodedSegment {
    pub tokens: Vec<String>,
    pub token_offsets_ms: Vec<i64>,
    pub token_end_offsets_ms: Vec<i64>,
}

/// Collapses ZipFA character-level CTC `[num_frames, vocab.len()]` log-probabilities into
/// space-prefixed word tokens with exact 20 ms acoustic start AND end timestamps.
pub fn decode_ctc_log_probs_to_words(
    log_probs: &[f32],
    num_frames: usize,
    vocab: &[String],
    frame_shift_ms: i64,
    time_offset_ms: i64,
    blank_id: usize,
) -> EnglishDecodedSegment {
    let vocab_size = vocab.len();
    if num_frames == 0 || vocab_size <= 1 || log_probs.len() < num_frames * vocab_size {
        return EnglishDecodedSegment::default();
    }

    let cap = num_frames / 6 + 4;
    let mut words = Vec::with_capacity(cap);
    let mut starts = Vec::with_capacity(cap);
    let mut ends = Vec::with_capacity(cap);

    let mut buf = String::with_capacity(24);
    let mut word_first_frame: i64 = -1;
    let mut word_last_frame: i64 = -1;
    let mut pending_space = false;
    let mut prev_token_id: isize = -1;
    let mut last_emitted_word_char = false;

    let flush_word = |buf: &mut String,
                      words: &mut Vec<String>,
                      starts: &mut Vec<i64>,
                      ends: &mut Vec<i64>,
                      word_first_frame: &mut i64,
                      word_last_frame: &mut i64,
                      pending_space: &mut bool,
                      last_emitted_word_char: &mut bool| {
        if buf.is_empty() {
            return;
        }
        let text = if *pending_space || !words.is_empty() {
            format!(" {buf}")
        } else {
            buf.clone()
        };
        words.push(text);
        let start_ms = (*word_first_frame * frame_shift_ms + time_offset_ms).max(0);
        let end_ms = ((*word_last_frame + 1) * frame_shift_ms + time_offset_ms)
            .max(start_ms + frame_shift_ms);
        starts.push(start_ms);
        ends.push(end_ms);
        buf.clear();
        *word_first_frame = -1;
        *word_last_frame = -1;
        *pending_space = false;
        *last_emitted_word_char = false;
    };

    for t in 0..num_frames {
        let base = t * vocab_size;
        let mut best_id = 0usize;
        let mut best_score = log_probs[base];
        for v in 1..vocab_size {
            let s = log_probs[base + v];
            if s > best_score {
                best_score = s;
                best_id = v;
            }
        }
        if best_id == blank_id {
            prev_token_id = blank_id as isize;
            last_emitted_word_char = false;
            continue;
        }
        if best_id as isize == prev_token_id {
            if last_emitted_word_char && word_first_frame >= 0 {
                word_last_frame = t as i64;
            }
            continue;
        }
        prev_token_id = best_id as isize;

        let piece = &vocab[best_id];
        if piece.is_empty() || (piece.starts_with('<') && piece.ends_with('>')) {
            last_emitted_word_char = false;
            continue;
        }
        if piece == SPACE_PIECE || piece == " " {
            flush_word(
                &mut buf,
                &mut words,
                &mut starts,
                &mut ends,
                &mut word_first_frame,
                &mut word_last_frame,
                &mut pending_space,
                &mut last_emitted_word_char,
            );
            pending_space = true;
        } else {
            if word_first_frame < 0 {
                word_first_frame = t as i64;
            }
            word_last_frame = t as i64;
            last_emitted_word_char = true;
            buf.push_str(piece);
        }
    }
    flush_word(
        &mut buf,
        &mut words,
        &mut starts,
        &mut ends,
        &mut word_first_frame,
        &mut word_last_frame,
        &mut pending_space,
        &mut last_emitted_word_char,
    );

    EnglishDecodedSegment {
        tokens: words,
        token_offsets_ms: starts,
        token_end_offsets_ms: ends,
    }
}

// ---------------------------------------------------------------------------
// Adaptive noise-floor energy VAD + streaming 15-second segmenter
// ---------------------------------------------------------------------------

const SILENCE_FLOOR_DB: f64 = -100.0;

pub struct EnglishEnergyVadScorer {
    history_capacity: usize,
    floor_percentile: usize,
    margin_db: f64,
    min_threshold_db: f64,
    max_threshold_db: f64,
    softness_db: f64,
    ring: Vec<f64>,
    ring_count: usize,
    ring_cursor: usize,
    sort_scratch: Vec<f64>,
    initial_noise_floor_db: Option<f64>,
    pub last_noise_floor_db: Option<f64>,
    pub last_threshold_db: Option<f64>,
}

impl EnglishEnergyVadScorer {
    pub fn new(initial_noise_floor_db: Option<f64>) -> Self {
        let history_seconds = 30usize;
        let history_capacity = history_seconds * SAMPLE_RATE / VAD_WINDOW_SAMPLES;
        let sanitized = initial_noise_floor_db
            .filter(|v| v.is_finite())
            .map(|v| v.max(SILENCE_FLOOR_DB));
        let mut scorer = Self {
            history_capacity,
            floor_percentile: 10,
            margin_db: 12.0,
            min_threshold_db: -55.0,
            max_threshold_db: -30.0,
            softness_db: 2.0,
            ring: vec![0.0; history_capacity],
            ring_count: 0,
            ring_cursor: 0,
            sort_scratch: Vec::new(),
            initial_noise_floor_db: sanitized,
            last_noise_floor_db: sanitized,
            last_threshold_db: None,
        };
        scorer.seed_initial_floor();
        scorer
    }

    fn seed_initial_floor(&mut self) {
        let Some(seed) = self.initial_noise_floor_db else {
            return;
        };
        let seed_count = (self.history_capacity / 2).max(1);
        for slot in &mut self.ring[..seed_count] {
            *slot = seed;
        }
        self.ring_count = seed_count;
        self.ring_cursor = seed_count % self.history_capacity;
    }

    pub fn window_db(samples: &[f32]) -> f64 {
        if samples.is_empty() {
            return SILENCE_FLOOR_DB;
        }
        let mut sum_sq = 0.0f64;
        for &v in samples {
            if !v.is_finite() {
                continue;
            }
            let d = f64::from(v);
            sum_sq += d * d;
        }
        if !sum_sq.is_finite() || sum_sq <= 0.0 {
            return SILENCE_FLOOR_DB;
        }
        let rms = (sum_sq / samples.len() as f64).sqrt();
        let db = 20.0 * rms.log10();
        if !db.is_finite() || db < SILENCE_FLOOR_DB {
            SILENCE_FLOOR_DB
        } else {
            db
        }
    }

    fn compute_threshold_db(&mut self) -> f64 {
        if self.ring_count == 0 {
            let Some(base) = self.initial_noise_floor_db else {
                return self.min_threshold_db;
            };
            self.last_noise_floor_db = Some(base);
            return (base + self.margin_db).clamp(self.min_threshold_db, self.max_threshold_db);
        }
        self.sort_scratch.clear();
        self.sort_scratch
            .extend_from_slice(&self.ring[..self.ring_count]);
        let idx = (((self.ring_count - 1) * self.floor_percentile) as f64 / 100.0)
            .round()
            .clamp(0.0, (self.ring_count - 1) as f64) as usize;
        let (_, nth, _) = self
            .sort_scratch
            .select_nth_unstable_by(idx, f64::total_cmp);
        let floor = *nth;
        self.last_noise_floor_db = Some(floor);
        (floor + self.margin_db).clamp(self.min_threshold_db, self.max_threshold_db)
    }

    pub fn score_contiguous(
        &mut self,
        pending_window: Option<&[f32]>,
        samples: &[f32],
        first_offset: usize,
        window_size: usize,
        chunk_window_count: usize,
    ) -> Vec<f64> {
        let total = usize::from(pending_window.is_some()) + chunk_window_count;
        let mut dbs = Vec::with_capacity(total);
        if let Some(pending) = pending_window {
            let db = Self::window_db(pending);
            dbs.push(db);
            self.ring[self.ring_cursor] = db;
            self.ring_cursor = (self.ring_cursor + 1) % self.history_capacity;
            if self.ring_count < self.history_capacity {
                self.ring_count += 1;
            }
        }
        let mut offset = first_offset;
        for _ in 0..chunk_window_count {
            let db = Self::window_db(&samples[offset..offset + window_size]);
            dbs.push(db);
            self.ring[self.ring_cursor] = db;
            self.ring_cursor = (self.ring_cursor + 1) % self.history_capacity;
            if self.ring_count < self.history_capacity {
                self.ring_count += 1;
            }
            offset += window_size;
        }
        let threshold = self.compute_threshold_db();
        self.last_threshold_db = Some(threshold);
        dbs.into_iter()
            .map(|db| 1.0 / (1.0 + (-(db - threshold) / self.softness_db).exp()))
            .collect()
    }
}

struct SampleWindow {
    buffer: Vec<f32>,
    start: u64,
    head: usize,
    len: usize,
}

impl SampleWindow {
    fn new() -> Self {
        Self {
            buffer: vec![0.0; SAMPLE_RATE * 4],
            start: 0,
            head: 0,
            len: 0,
        }
    }

    fn reset_to(&mut self, absolute: u64) {
        self.start = absolute;
        self.head = 0;
        self.len = 0;
    }

    fn ensure_capacity(&mut self, extra: usize) {
        let needed = self.len + extra;
        if self.head + needed <= self.buffer.len() {
            return;
        }
        if needed <= self.buffer.len() && self.head > 0 {
            self.buffer.copy_within(self.head..self.head + self.len, 0);
            self.head = 0;
            return;
        }
        let mut capacity = self.buffer.len().max(1024);
        while capacity < needed {
            capacity <<= 1;
        }
        let mut grown = vec![0.0; capacity];
        grown[..self.len].copy_from_slice(&self.buffer[self.head..self.head + self.len]);
        self.buffer = grown;
        self.head = 0;
    }

    fn append(&mut self, samples: &[f32]) {
        self.ensure_capacity(samples.len());
        let dst = self.head + self.len;
        self.buffer[dst..dst + samples.len()].copy_from_slice(samples);
        self.len += samples.len();
    }

    fn drop_before(&mut self, absolute: u64) {
        if absolute <= self.start {
            return;
        }
        let drop = (absolute - self.start).min(self.len as u64) as usize;
        self.head += drop;
        self.len -= drop;
        self.start += drop as u64;
        if self.len == 0 {
            self.head = 0;
            self.start = absolute;
        }
    }

    fn slice(&self, from: u64, to: u64) -> Vec<f32> {
        debug_assert!(from >= self.start && to <= self.start + self.len as u64 && from <= to);
        let start_idx = self.head + (from - self.start) as usize;
        let end_idx = self.head + (to - self.start) as usize;
        self.buffer[start_idx..end_idx].to_vec()
    }
}

pub struct EnglishVadSegmenter {
    pub scorer: EnglishEnergyVadScorer,
    threshold: f64,
    min_silence_samples: u64,
    min_speech_samples: u64,
    speech_pad_samples: u64,
    max_segment_samples: u64,
    force_split_lookback_samples: u64,
    pending: [f32; VAD_WINDOW_SAMPLES],
    pending_len: usize,
    total_samples: Option<u64>,
    vad_samples: u64,
    skip_remaining: u64,
    retained: SampleWindow,
    speech_start: Option<u64>,
    silence_start: Option<u64>,
    probs: Vec<f64>,
    last_padded_end: u64,
}

impl EnglishVadSegmenter {
    pub fn new(scorer: EnglishEnergyVadScorer, max_segment_ms: i64) -> Self {
        let ms_to_samples = |ms: i64| (ms as u64) * (SAMPLE_RATE as u64) / 1000;
        Self {
            scorer,
            threshold: 0.5,
            min_silence_samples: ms_to_samples(500),
            min_speech_samples: ms_to_samples(200),
            speech_pad_samples: ms_to_samples(500),
            max_segment_samples: ms_to_samples(max_segment_ms.max(FORCE_SPLIT_LOOKBACK_MS + 1000)),
            force_split_lookback_samples: ms_to_samples(FORCE_SPLIT_LOOKBACK_MS),
            pending: [0.0; VAD_WINDOW_SAMPLES],
            pending_len: 0,
            total_samples: None,
            vad_samples: 0,
            skip_remaining: 0,
            retained: SampleWindow::new(),
            speech_start: None,
            silence_start: None,
            probs: Vec::with_capacity(640),
            last_padded_end: 0,
        }
    }

    pub fn in_progress_speech_start_sample(&self) -> Option<u64> {
        self.speech_start
            .map(|start| self.last_padded_end.max(start.saturating_sub(self.speech_pad_samples)))
    }

    pub fn feed(&mut self, start_sample: u64, samples: &[f32]) -> Vec<EnglishSpeechSegment> {
        if self.total_samples.is_none() {
            self.total_samples = Some(start_sample);
            let w = VAD_WINDOW_SAMPLES as u64;
            self.vad_samples = start_sample.div_ceil(w) * w;
            self.skip_remaining = self.vad_samples - start_sample;
            self.last_padded_end = start_sample;
            self.retained.reset_to(start_sample);
        } else {
            debug_assert_eq!(self.total_samples, Some(start_sample));
        }

        if samples.is_empty() {
            return Vec::new();
        }
        *self.total_samples.as_mut().unwrap() += samples.len() as u64;
        self.retained.append(samples);

        let mut offset = 0usize;
        if self.skip_remaining > 0 {
            let skip = (self.skip_remaining as usize).min(samples.len());
            offset += skip;
            self.skip_remaining -= skip as u64;
        }

        let mut pending_ready = [0.0f32; VAD_WINDOW_SAMPLES];
        let mut has_pending_ready = false;
        if self.pending_len > 0 {
            let need = VAD_WINDOW_SAMPLES - self.pending_len;
            if samples.len() - offset < need {
                let avail = samples.len() - offset;
                self.pending[self.pending_len..self.pending_len + avail]
                    .copy_from_slice(&samples[offset..]);
                self.pending_len += avail;
                return Vec::new();
            }
            self.pending[self.pending_len..VAD_WINDOW_SAMPLES]
                .copy_from_slice(&samples[offset..offset + need]);
            offset += need;
            pending_ready = self.pending;
            has_pending_ready = true;
            self.pending_len = 0;
        }

        let first_chunk_offset = offset;
        let chunk_window_count = (samples.len() - offset) / VAD_WINDOW_SAMPLES;
        offset += chunk_window_count * VAD_WINDOW_SAMPLES;
        let rem_len = samples.len() - offset;
        let total_windows = usize::from(has_pending_ready) + chunk_window_count;
        if total_windows == 0 {
            if rem_len > 0 {
                self.pending[..rem_len].copy_from_slice(&samples[offset..]);
                self.pending_len = rem_len;
            }
            return Vec::new();
        }

        let scores = self.scorer.score_contiguous(
            has_pending_ready.then_some(&pending_ready[..]),
            samples,
            first_chunk_offset,
            VAD_WINDOW_SAMPLES,
            chunk_window_count,
        );
        if rem_len > 0 {
            self.pending[..rem_len].copy_from_slice(&samples[offset..]);
            self.pending_len = rem_len;
        }

        let mut out = Vec::new();
        for prob in scores {
            self.process_window(prob, &mut out);
        }
        out
    }

    pub fn flush(&mut self) -> Vec<EnglishSpeechSegment> {
        let mut out = Vec::new();
        if self.speech_start.is_some() {
            let end = self.silence_start.unwrap_or(self.vad_samples);
            self.finalize_segment(end, &mut out, false);
        }
        self.pending_len = 0;
        if let Some(total) = self.total_samples {
            self.retained.drop_before(total);
        }
        out
    }

    fn process_window(&mut self, prob: f64, out: &mut Vec<EnglishSpeechSegment>) {
        let window_start = self.vad_samples;
        self.vad_samples += VAD_WINDOW_SAMPLES as u64;
        let window_end = self.vad_samples;

        if prob >= self.threshold {
            if self.speech_start.is_none() {
                self.speech_start = Some(window_start);
                self.probs.clear();
            }
            self.silence_start = None;
            self.probs.push(prob);
        } else if self.speech_start.is_some() {
            let silence_start = *self.silence_start.get_or_insert(window_start);
            self.probs.push(prob);
            if window_end - silence_start >= self.min_silence_samples {
                self.finalize_segment(silence_start, out, false);
            }
        } else {
            self.retained.drop_before(
                self.last_padded_end
                    .max(window_end.saturating_sub(self.speech_pad_samples)),
            );
            return;
        }

        if let Some(speech_start) = self.speech_start
            && window_end - speech_start >= self.max_segment_samples
        {
            self.force_split(out);
        }
    }

    fn finalize_segment(
        &mut self,
        end: u64,
        out: &mut Vec<EnglishSpeechSegment>,
        contiguous_next: bool,
    ) {
        let Some(start) = self.speech_start else {
            return;
        };
        let total_samples = self.total_samples.unwrap_or(end);
        if end > start && end - start >= self.min_speech_samples {
            let padded_start = self
                .last_padded_end
                .max(start.saturating_sub(self.speech_pad_samples));
            let end_pad = if contiguous_next {
                0
            } else {
                self.speech_pad_samples.min(self.min_silence_samples / 2)
            };
            let padded_end = total_samples.min(end + end_pad);
            out.push(EnglishSpeechSegment {
                start_sample: padded_start,
                samples: self.retained.slice(padded_start, padded_end),
                raw_start_ms: (start * 1000 / SAMPLE_RATE as u64) as i64,
                raw_end_ms: (end * 1000 / SAMPLE_RATE as u64) as i64,
            });
            self.last_padded_end = padded_end;
        } else if contiguous_next {
            self.last_padded_end = self.last_padded_end.max(end);
        }
        self.speech_start = None;
        self.silence_start = None;
        self.probs.clear();
        if !contiguous_next {
            self.retained.drop_before(
                self.last_padded_end
                    .max(self.vad_samples.saturating_sub(self.speech_pad_samples)),
            );
        }
    }

    fn force_split(&mut self, out: &mut Vec<EnglishSpeechSegment>) {
        let Some(speech_start) = self.speech_start else {
            return;
        };
        let window_count = self.probs.len();
        let lookback_windows = window_count.min(
            (self.force_split_lookback_samples / VAD_WINDOW_SAMPLES as u64) as usize,
        );
        let mut best_index = window_count.saturating_sub(lookback_windows);
        for i in best_index..window_count {
            if self.probs[i] < self.probs[best_index] {
                best_index = i;
            }
        }
        if best_index == 0 && window_count > 1 {
            best_index = 1;
        }
        let cut = speech_start + best_index as u64 * VAD_WINDOW_SAMPLES as u64;
        let tail: Vec<f64> = self.probs[best_index..].to_vec();
        self.finalize_segment(cut, out, true);

        self.speech_start = Some(cut);
        self.probs = tail;
        let mut silence_from = self.probs.len();
        while silence_from > 0 && self.probs[silence_from - 1] < self.threshold {
            silence_from -= 1;
        }
        self.silence_start = if silence_from == self.probs.len() {
            None
        } else {
            Some(cut + silence_from as u64 * VAD_WINDOW_SAMPLES as u64)
        };
        self.last_padded_end = self.last_padded_end.max(cut);
        self.retained.drop_before(cut);
    }
}

// ---------------------------------------------------------------------------
// Separate crash-safe English transcript checkpoint store (`sasayaki_transcript_en.json`)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
struct EnglishTranscriptHeader {
    version: u32,
    model_id: String,
    duration: f64,
    #[serde(default)]
    audio_size: Option<u64>,
    #[serde(default)]
    audio_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio_fingerprint: Option<String>,
}

/// Computes a fast sampled SHA-256 fingerprint over file size + head/middle/tail 64 KiB
/// (identical to mobile `sampledAudioFingerprint`), preventing same-name/same-size audio collisions.
pub fn sampled_audio_fingerprint(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    if size == 0 {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(size.to_be_bytes());
    let sample_size = (size.min(64 * 1024)) as usize;
    let mut buf = vec![0u8; sample_size];
    let mut offsets = vec![0u64, (size.saturating_sub(sample_size as u64)) / 2, size - sample_size as u64];
    offsets.dedup();
    for offset in offsets {
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut buf).ok()?;
        hasher.update(&buf);
    }
    Some(sha256_hex(hasher))
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct EnglishTranscribedSegment {
    #[serde(rename = "s")]
    pub start_ms: i64,
    #[serde(rename = "e")]
    pub end_ms: i64,
    #[serde(rename = "rs")]
    pub raw_start_ms: i64,
    #[serde(rename = "re")]
    pub raw_end_ms: i64,
    #[serde(rename = "t")]
    pub tokens: Vec<String>,
    #[serde(rename = "m")]
    pub token_times_ms: Vec<i64>,
    #[serde(rename = "me", default, skip_serializing_if = "Option::is_none")]
    pub token_end_times_ms: Option<Vec<i64>>,
}

impl EnglishTranscribedSegment {
    pub fn from_decoded(
        speech: &EnglishSpeechSegment,
        decoded: EnglishDecodedSegment,
    ) -> Self {
        let base_ms = speech.start_ms();
        let token_times_ms = decoded
            .token_offsets_ms
            .into_iter()
            .map(|o| base_ms + o)
            .collect();
        let token_end_times_ms = if decoded.token_end_offsets_ms.is_empty() {
            None
        } else {
            Some(
                decoded
                    .token_end_offsets_ms
                    .into_iter()
                    .map(|o| base_ms + o)
                    .collect(),
            )
        };
        Self {
            start_ms: base_ms,
            end_ms: speech.end_ms(),
            raw_start_ms: speech.raw_start_ms,
            raw_end_ms: speech.raw_end_ms,
            tokens: decoded.tokens,
            token_times_ms,
            token_end_times_ms,
        }
    }

    pub fn has_words(&self) -> bool {
        self.tokens.iter().any(|t| !t.trim().is_empty())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct EnglishCheckpointRecord {
    #[serde(rename = "rsmp")]
    pub resume_sample: u64,
    #[serde(rename = "th")]
    pub through: f64,
    #[serde(rename = "nf", default, skip_serializing_if = "Option::is_none")]
    pub vad_noise_floor_db: Option<f64>,
    #[serde(rename = "segs", default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<EnglishTranscribedSegment>,
}

#[derive(Default, Clone)]
pub struct EnglishTranscript {
    pub duration: f64,
    audio_size: Option<u64>,
    pub audio_name: Option<String>,
    pub audio_path: Option<String>,
    audio_fingerprint: Option<String>,
    pub through: f64,
    pub resume_sample: u64,
    pub vad_noise_floor_db: Option<f64>,
    pub segments: Vec<EnglishTranscribedSegment>,
    persisted: bool,
    valid_end_bytes: u64,
}

impl EnglishTranscript {
    pub fn load(path: &Path) -> Option<Self> {
        let data = fs::read(path).ok()?;
        let mut offset: usize = 0;

        fn next_line<'a>(data: &'a [u8], offset: &mut usize) -> Option<(&'a [u8], usize, bool)> {
            while *offset < data.len() && data[*offset] == b'\n' {
                *offset += 1;
            }
            if *offset >= data.len() {
                return None;
            }
            let start = *offset;
            if let Some(rel_nl) = data[start..].iter().position(|&b| b == b'\n') {
                let end = start + rel_nl;
                *offset = end + 1;
                Some((&data[start..end], *offset, true))
            } else {
                let end = data.len();
                *offset = end;
                Some((&data[start..end], end, false))
            }
        }

        let (header_line, header_end, _) = next_line(&data, &mut offset)?;
        let header: EnglishTranscriptHeader = serde_json::from_slice(header_line).ok()?;
        if header.version != 1
            || header.model_id != MODEL_ID
            || !header.duration.is_finite()
            || header.duration <= 0.0
        {
            return None;
        }
        let mut transcript = Self {
            duration: header.duration,
            audio_size: header.audio_size,
            audio_name: header.audio_name,
            audio_path: header.audio_path,
            audio_fingerprint: header.audio_fingerprint,
            persisted: true,
            valid_end_bytes: header_end as u64,
            ..Self::default()
        };

        while let Some((line, line_end, had_newline)) = next_line(&data, &mut offset) {
            if line.iter().all(|b| b.is_ascii_whitespace()) {
                transcript.valid_end_bytes = line_end as u64;
                continue;
            }
            match serde_json::from_slice::<EnglishCheckpointRecord>(line) {
                Ok(record) if Self::is_valid_record(&record) => {
                    transcript.apply_record(record);
                    transcript.valid_end_bytes = line_end as u64;
                }
                _ => {
                    // Only tolerate a partial/corrupt trailing line at the very end of the file
                    // (mid-write crash). Any corruption in the middle invalidates the checkpoint
                    // so we never skip lost audio ranges.
                    let only_trailing_ws = data[offset..]
                        .iter()
                        .all(|b| b.is_ascii_whitespace());
                    if !had_newline || only_trailing_ws {
                        break;
                    }
                    return None;
                }
            }
        }
        Some(transcript)
    }

    fn is_valid_record(record: &EnglishCheckpointRecord) -> bool {
        record.through.is_finite()
            && record.through >= 0.0
            && record.segments.iter().all(|seg| {
                seg.tokens.len() == seg.token_times_ms.len()
                    && seg
                        .token_end_times_ms
                        .as_ref()
                        .is_none_or(|e| e.len() == seg.tokens.len())
            })
    }

    pub fn open_fresh(duration: f64, audio: &Path) -> Result<Self, String> {
        let size = fs::metadata(audio).map_err(|e| e.to_string())?.len();
        let name = audio
            .file_name()
            .ok_or("Could not read audio file name")?
            .to_string_lossy()
            .into_owned();
        let fingerprint = sampled_audio_fingerprint(audio);
        Ok(Self {
            duration,
            audio_size: Some(size),
            audio_name: Some(name),
            audio_path: Some(audio.to_string_lossy().into_owned()),
            audio_fingerprint: fingerprint,
            ..Self::default()
        })
    }

    pub fn open(path: &Path, duration: f64, audio: &Path) -> Result<Self, String> {
        let size = fs::metadata(audio).map_err(|e| e.to_string())?.len();
        let name = audio
            .file_name()
            .ok_or("Could not read audio file name")?
            .to_string_lossy()
            .into_owned();
        let fingerprint = sampled_audio_fingerprint(audio);
        if let Some(mut saved) = Self::load(path)
            && (saved.duration - duration).abs() < 0.05
            && saved.matches_audio(&name, size, fingerprint.as_deref())
        {
            saved.audio_path = Some(audio.to_string_lossy().into_owned());
            return Ok(saved);
        }
        Self::open_fresh(duration, audio)
    }

    pub fn matches_audio_file(&self, audio: &Path) -> bool {
        let Ok(meta) = fs::metadata(audio) else {
            return false;
        };
        let Some(name) = audio.file_name().map(|n| n.to_string_lossy()) else {
            return false;
        };
        let fingerprint = sampled_audio_fingerprint(audio);
        self.matches_audio(&name, meta.len(), fingerprint.as_deref())
    }

    pub fn matches_audio(&self, name: &str, size: u64, fingerprint: Option<&str>) -> bool {
        self.audio_size.is_none_or(|s| s == size)
            && self.audio_name.as_deref().is_none_or(|n| n == name)
            && match (self.audio_fingerprint.as_deref(), fingerprint) {
                (Some(saved), Some(cur)) => saved == cur,
                _ => true,
            }
    }

    pub fn has_recognized_words(&self) -> bool {
        self.segments.iter().any(EnglishTranscribedSegment::has_words)
    }

    pub fn is_complete(&self) -> bool {
        self.duration > 0.0 && self.through + 1.5 >= self.duration && self.has_recognized_words()
    }

    fn apply_record(&mut self, record: EnglishCheckpointRecord) {
        if record.resume_sample >= self.resume_sample {
            self.resume_sample = record.resume_sample;
        }
        if record.through.is_finite() {
            self.through = self.through.max(record.through.min(self.duration));
        }
        if let Some(nf) = record.vad_noise_floor_db.filter(|v| v.is_finite()) {
            self.vad_noise_floor_db = Some(nf);
        }
        for seg in record.segments {
            if seg.tokens.len() == seg.token_times_ms.len()
                && seg
                    .token_end_times_ms
                    .as_ref()
                    .is_none_or(|e| e.len() == seg.tokens.len())
            {
                self.segments.push(seg);
            }
        }
    }

    /// Persists a checkpoint batch durably before mutating in-memory state:
    /// - First write atomically writes Header + first batch in a single file replacement (so a crash
    ///   never leaves a header-only file clobbering a prior checkpoint).
    /// - Subsequent writes truncate any incomplete crash tail at `valid_end_bytes`, append the new
    ///   JSONL line, and sync to disk before advancing `valid_end_bytes` and in-memory state.
    pub fn append_batch(
        &mut self,
        path: &Path,
        resume_sample: u64,
        through: f64,
        vad_noise_floor_db: Option<f64>,
        segments: &[EnglishTranscribedSegment],
    ) -> Result<(), String> {
        let record = EnglishCheckpointRecord {
            resume_sample,
            through,
            vad_noise_floor_db,
            segments: segments.to_vec(),
        };
        let mut record_line = Vec::new();
        serde_json::to_writer(&mut record_line, &record).map_err(|e| e.to_string())?;
        record_line.push(b'\n');

        if !self.persisted {
            let mut combined = Vec::new();
            serde_json::to_writer(
                &mut combined,
                &EnglishTranscriptHeader {
                    version: 1,
                    model_id: MODEL_ID.to_string(),
                    duration: self.duration,
                    audio_size: self.audio_size,
                    audio_name: self.audio_name.clone(),
                    audio_path: self.audio_path.clone(),
                    audio_fingerprint: self.audio_fingerprint.clone(),
                },
            )
            .map_err(|e| e.to_string())?;
            combined.push(b'\n');
            combined.extend_from_slice(&record_line);
            write_atomic(path, &combined).map_err(|e| e.to_string())?;
            self.persisted = true;
            self.valid_end_bytes = combined.len() as u64;
            self.apply_record(record);
            return Ok(());
        }

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| e.to_string())?;
        let current_len = file.metadata().map_err(|e| e.to_string())?.len();
        if current_len < self.valid_end_bytes {
            return Err("English transcript file is shorter than last committed checkpoint".into());
        }
        if current_len > self.valid_end_bytes {
            file.set_len(self.valid_end_bytes).map_err(|e| e.to_string())?;
        }
        file.seek(SeekFrom::Start(self.valid_end_bytes))
            .map_err(|e| e.to_string())?;
        file.write_all(&record_line).map_err(|e| e.to_string())?;
        file.sync_data().map_err(|e| e.to_string())?;
        self.valid_end_bytes += record_line.len() as u64;
        self.apply_record(record);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Model downloader / integrity verification
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, PartialEq)]
struct InstalledStamp {
    sha256: String,
    bytes: u64,
    modified: SystemTime,
}

impl InstalledStamp {
    fn stamp(path: &Path, sha256: &str) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            sha256: sha256.to_string(),
            bytes: meta.len(),
            modified: meta.modified().ok()?,
        })
    }
}

fn sha256_hex(hasher: Sha256) -> String {
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn file_sha256(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(sha256_hex(hasher))
}

pub fn model_dir(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("Verdandi")
        .join(MODEL_ID))
}

pub fn cached_pack_if_verified(root: &Path) -> Option<PathBuf> {
    let target = root.join(PACK_FILE);
    let current = InstalledStamp::stamp(&target, MODEL_SHA256)?;
    if current.bytes != MODEL_BYTES {
        return None;
    }
    let marker = root.join("installed.json");
    let installed: HashMap<String, InstalledStamp> = library::read_json(&marker).unwrap_or_default();
    if installed.get(PACK_FILE) == Some(&current) {
        return Some(target);
    }
    if file_sha256(&target).as_deref() == Some(MODEL_SHA256) {
        let mut updated = installed;
        updated.insert(PACK_FILE.to_string(), current);
        library::write_json(&marker, &updated).ok();
        return Some(target);
    }
    None
}

pub async fn install_model_into(
    root: PathBuf,
    on_download: impl Fn(f64) + Send + Sync,
    cancel: &CancellationToken,
) -> Result<PathBuf, String> {
    if let Some(verified) = cached_pack_if_verified(&root) {
        return Ok(verified);
    }
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let target = root.join(PACK_FILE);
    let part = root.join(format!("{PACK_FILE}.part"));
    on_download(0.0);

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| format!("Could not initialize HTTP client: {e}"))?;

    let response = tokio::select! {
        _ = cancel.cancelled() => return Ok(target),
        resp = client.get(MODEL_URL).send() => resp,
    };
    let mut response = response
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| format!("Could not download {PACK_FILE}: {e}"))?;

    let mut file = File::create(&part).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut received: u64 = 0;
    let mut last_percent: Option<u64> = Some(0);
    loop {
        let chunk = tokio::select! {
            _ = cancel.cancelled() => {
                drop(file);
                fs::remove_file(&part).ok();
                return Ok(target);
            }
            chunk = response.chunk() => match chunk {
                Ok(c) => c,
                Err(e) => {
                    drop(file);
                    fs::remove_file(&part).ok();
                    return Err(format!("Could not download {PACK_FILE}: {e}"));
                }
            }
        };
        let Some(chunk) = chunk else { break };
        hasher.update(&chunk);
        if let Err(e) = file.write_all(&chunk) {
            drop(file);
            fs::remove_file(&part).ok();
            return Err(e.to_string());
        }
        received = received.saturating_add(chunk.len() as u64);
        let step = (received.saturating_mul(100) / MODEL_BYTES.max(1)).min(100);
        if last_percent != Some(step) {
            last_percent = Some(step);
            on_download((received as f64 / MODEL_BYTES.max(1) as f64).min(1.0));
        }
    }
    file.sync_all().map_err(|e| e.to_string())?;
    drop(file);

    if received != MODEL_BYTES || sha256_hex(hasher) != MODEL_SHA256 {
        fs::remove_file(&part).ok();
        return Err(format!("Downloaded {PACK_FILE} failed integrity verification"));
    }
    if let Err(e) = library::rename_retrying(&part, &target) {
        fs::remove_file(&part).ok();
        return Err(e.to_string());
    }
    let stamp = InstalledStamp::stamp(&target, MODEL_SHA256)
        .ok_or_else(|| format!("Could not stat {PACK_FILE}"))?;
    let marker = root.join("installed.json");
    let mut installed: HashMap<String, InstalledStamp> =
        library::read_json(&marker).unwrap_or_default();
    installed.insert(PACK_FILE.to_string(), stamp);
    library::write_json(&marker, &installed)?;
    on_download(1.0);
    Ok(target)
}

// ---------------------------------------------------------------------------
// Bounded strictly in-order parallel transcription pipeline
// ---------------------------------------------------------------------------

pub fn worker_count_for_performance(performance: i32) -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    match performance {
        0 => {
            if cores >= 8 {
                3
            } else if cores >= 4 {
                2
            } else {
                1
            }
        }
        2 => {
            if cores >= 16 {
                10
            } else if cores >= 12 {
                8
            } else if cores >= 8 {
                6
            } else if cores >= 4 {
                4
            } else if cores >= 2 {
                2
            } else {
                1
            }
        }
        _ => {
            if cores >= 12 {
                6
            } else if cores >= 8 {
                4
            } else if cores >= 4 {
                3
            } else if cores >= 2 {
                2
            } else {
                1
            }
        }
    }
}

pub fn max_allowed_decode_shortfall_seconds(total_duration: f64) -> f64 {
    if !total_duration.is_finite() || total_duration <= 0.0 {
        return 0.0;
    }
    let long_file = (total_duration * 0.02).clamp(15.0, 60.0);
    let short_file = (total_duration * 0.15).max(1.5_f64.min(total_duration * 0.25));
    long_file.min(short_file)
}

struct InFlightLimiter {
    state: Mutex<usize>,
    cvar: Condvar,
    aborted: AtomicBool,
}

impl InFlightLimiter {
    fn new(permits: usize) -> Self {
        Self {
            state: Mutex::new(permits.max(1)),
            cvar: Condvar::new(),
            aborted: AtomicBool::new(false),
        }
    }

    fn acquire(&self, cancel: &CancellationToken) -> bool {
        let mut guard = self.state.lock().unwrap();
        while *guard == 0 {
            if self.aborted.load(Ordering::Acquire) || cancel.is_cancelled() {
                return false;
            }
            let (g, _) = self
                .cvar
                .wait_timeout(guard, Duration::from_millis(50))
                .unwrap();
            guard = g;
        }
        if self.aborted.load(Ordering::Acquire) || cancel.is_cancelled() {
            return false;
        }
        *guard -= 1;
        true
    }

    fn release(&self, count: usize) {
        if count == 0 {
            return;
        }
        let mut guard = self.state.lock().unwrap();
        *guard += count;
        self.cvar.notify_all();
    }

    fn abort(&self) {
        self.aborted.store(true, Ordering::Release);
        self.cvar.notify_all();
    }
}

struct PendingSpeechWork {
    speech: Option<EnglishSpeechSegment>,
    resume_sample: u64,
    through_seconds: f64,
    vad_noise_floor_db: Option<f64>,
}

struct CompletedSpeechWork {
    segment: Option<EnglishTranscribedSegment>,
    resume_sample: u64,
    through_seconds: f64,
    vad_noise_floor_db: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct EnglishBatch {
    pub segments: Vec<EnglishTranscribedSegment>,
    pub resume_sample: u64,
    pub through_seconds: f64,
    pub vad_noise_floor_db: Option<f64>,
}

/// Runs Verdandi transcription over `[from_sample, duration]` using Windows Media Foundation
/// normalized 16 kHz mono PCM, adaptive energy VAD (15s max segment), and a bounded strictly
/// in-order parallel worker pool.
#[cfg(windows)]
pub fn transcribe_file(
    model: Arc<VerdandiModel>,
    audio_path: &Path,
    duration: f64,
    from_sample: u64,
    initial_vad_noise_floor_db: Option<f64>,
    performance: i32,
    cancel: &CancellationToken,
    mut on_batch: impl FnMut(EnglishBatch) -> Result<(), String>,
) -> Result<(), String> {
    use crate::pcm::{MonoReader, with_media_foundation};

    if !duration.is_finite() || duration <= 0.0 {
        return Err("Audio duration is invalid".to_string());
    }
    let workers = worker_count_for_performance(performance).max(1);
    let max_in_flight = (workers * 2).max(2);

    let limiter = Arc::new(InFlightLimiter::new(max_in_flight));
    let (work_tx, work_rx) = sync_channel::<(u64, PendingSpeechWork)>(max_in_flight);
    let work_rx = Arc::new(Mutex::new(work_rx));
    let (done_tx, done_rx) =
        sync_channel::<(u64, Result<CompletedSpeechWork, String>)>(max_in_flight);

    let producer_path = audio_path.to_path_buf();
    let producer_mime = crate::sasayaki::audio_mime(audio_path);
    let producer_cancel = cancel.clone();
    let producer_limiter = Arc::clone(&limiter);
    let producer_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let producer_err_slot = Arc::clone(&producer_err);
    let expected_total_seq = Arc::new(AtomicU64::new(0));
    let producer_total_seq = Arc::clone(&expected_total_seq);

    let producer_handle = std::thread::Builder::new()
        .name("verdandi-producer".into())
        .spawn(move || {
            let mut next_seq: u64 = 0;
            let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let res: Result<(), String> = with_media_foundation(|| {
                    let from_sec = from_sample as f64 / SAMPLE_RATE as f64;
                    // 1s pre-roll guarantees Media Foundation lands cleanly on or before `from_sample`.
                    let seek_from = (from_sec - 1.0).max(0.0);
                    let mut reader = MonoReader::open(&producer_path, producer_mime, seek_from)?;
                    let mut vad = EnglishVadSegmenter::new(
                        EnglishEnergyVadScorer::new(initial_vad_noise_floor_db),
                        MAX_VERDANDI_SEGMENT_MS,
                    );
                    let mut sample_pos = from_sample;
                    let mut decoded_any = false;
                    let mut last_silence_progress = from_sample;
                    let mut chunk = vec![0.0f32; SAMPLE_RATE];
                    let mut submit = |work: PendingSpeechWork| -> bool {
                        if !producer_limiter.acquire(&producer_cancel) {
                            return false;
                        }
                        let seq = next_seq;
                        next_seq += 1;
                        if work_tx.send((seq, work)).is_err() {
                            producer_limiter.release(1);
                            return false;
                        }
                        true
                    };

                    loop {
                        if producer_cancel.is_cancelled()
                            || producer_limiter.aborted.load(Ordering::Acquire)
                        {
                            return Ok(());
                        }
                        let n = reader.read_normalized(sample_pos as usize, &mut chunk)?;
                        if n == 0 {
                            break;
                        }
                        decoded_any = true;
                        let speech_segments = vad.feed(sample_pos, &chunk[..n]);
                        sample_pos += n as u64;

                        if !speech_segments.is_empty() {
                            let floor_db = vad.scorer.last_noise_floor_db;
                            for speech in speech_segments {
                                let through = (speech.end_sample() as f64 / SAMPLE_RATE as f64)
                                    .min(duration);
                                let resume_sample = speech.end_sample();
                                if !submit(PendingSpeechWork {
                                    speech: Some(speech),
                                    resume_sample,
                                    through_seconds: through,
                                    vad_noise_floor_db: floor_db,
                                }) {
                                    return Ok(());
                                }
                            }
                            last_silence_progress =
                                vad.in_progress_speech_start_sample().unwrap_or(sample_pos);
                        } else if vad.in_progress_speech_start_sample().is_none()
                            && sample_pos.saturating_sub(last_silence_progress)
                                >= SILENCE_PROGRESS_STEP_SAMPLES
                        {
                            last_silence_progress = sample_pos;
                            let through = (sample_pos as f64 / SAMPLE_RATE as f64).min(duration);
                            if !submit(PendingSpeechWork {
                                speech: None,
                                resume_sample: sample_pos,
                                through_seconds: through,
                                vad_noise_floor_db: vad.scorer.last_noise_floor_db,
                            }) {
                                return Ok(());
                            }
                        }
                    }

                    if producer_cancel.is_cancelled()
                        || producer_limiter.aborted.load(Ordering::Acquire)
                    {
                        return Ok(());
                    }

                    let tail_segments = vad.flush();
                    let tail_floor = vad.scorer.last_noise_floor_db;
                    for speech in tail_segments {
                        let through =
                            (speech.end_sample() as f64 / SAMPLE_RATE as f64).min(duration);
                        let resume_sample = speech.end_sample();
                        if !submit(PendingSpeechWork {
                            speech: Some(speech),
                            resume_sample,
                            through_seconds: through,
                            vad_noise_floor_db: tail_floor,
                        }) {
                            return Ok(());
                        }
                    }

                    let decoded_end_sec = sample_pos as f64 / SAMPLE_RATE as f64;
                    let missing_sec = duration - decoded_end_sec;
                    let max_shortfall = max_allowed_decode_shortfall_seconds(duration);
                    let no_audio_tol = 3.0_f64.min(duration * 0.25);
                    if (!decoded_any && from_sec + no_audio_tol < duration)
                        || missing_sec > max_shortfall
                    {
                        *producer_err_slot.lock().unwrap() = Some(format!(
                            "Audio ended unexpectedly early at {decoded_end_sec:.1}s (expected {duration:.1}s)"
                        ));
                        producer_limiter.abort();
                        return Ok(());
                    }

                    let _ = submit(PendingSpeechWork {
                        speech: None,
                        resume_sample: sample_pos,
                        through_seconds: duration,
                        vad_noise_floor_db: tail_floor,
                    });
                    Ok(())
                })
                .map_err(|e| format!("Could not read audio file: {e}"));

                if let Err(err) = res {
                    *producer_err_slot.lock().unwrap() = Some(err);
                    producer_limiter.abort();
                }
            }));
            if panic_res.is_err() {
                *producer_err_slot.lock().unwrap() =
                    Some("Verdandi audio producer thread panicked unexpectedly".to_string());
                producer_limiter.abort();
            }
            producer_total_seq.store(next_seq, Ordering::Release);
            drop(work_tx);
        })
        .map_err(|e| format!("Failed to spawn Verdandi producer thread: {e}"))?;

    let mut worker_handles = Vec::with_capacity(workers);
    for idx in 0..workers {
        let model = Arc::clone(&model);
        let work_rx = Arc::clone(&work_rx);
        let worker_done_tx = done_tx.clone();
        let worker_cancel = cancel.clone();
        let worker_limiter = Arc::clone(&limiter);
        let spawn_res = std::thread::Builder::new()
            .name(format!("verdandi-worker-{idx}"))
            .spawn(move || loop {
                if worker_cancel.is_cancelled() || worker_limiter.aborted.load(Ordering::Acquire) {
                    break;
                }
                let item = {
                    let guard = work_rx.lock().unwrap();
                    guard.recv()
                };
                let Ok((seq, work)) = item else {
                    break;
                };
                if worker_cancel.is_cancelled() || worker_limiter.aborted.load(Ordering::Acquire) {
                    break;
                }
                let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    match work.speech {
                        Some(speech) => model.decode_segment(&speech).map(|decoded| {
                            let seg = EnglishTranscribedSegment::from_decoded(&speech, decoded);
                            CompletedSpeechWork {
                                segment: Some(seg),
                                resume_sample: work.resume_sample,
                                through_seconds: work.through_seconds,
                                vad_noise_floor_db: work.vad_noise_floor_db,
                            }
                        }),
                        None => Ok(CompletedSpeechWork {
                            segment: None,
                            resume_sample: work.resume_sample,
                            through_seconds: work.through_seconds,
                            vad_noise_floor_db: work.vad_noise_floor_db,
                        }),
                    }
                })) {
                    Ok(res) => res,
                    Err(_) => Err("Verdandi worker thread panicked during recognition".to_string()),
                };
                if result.is_err() {
                    worker_limiter.abort();
                }
                if worker_done_tx.send((seq, result)).is_err() {
                    break;
                }
            });
        match spawn_res {
            Ok(handle) => worker_handles.push(handle),
            Err(e) => {
                limiter.abort();
                drop(done_tx);
                drop(done_rx);
                let _ = producer_handle.join();
                for h in worker_handles {
                    let _ = h.join();
                }
                return Err(format!("Failed to spawn Verdandi worker thread: {e}"));
            }
        }
    }
    drop(done_tx);

    let mut next_emit_seq: u64 = 0;
    let mut reorder: BTreeMap<u64, CompletedSpeechWork> = BTreeMap::new();
    let mut pipeline_err: Option<String> = None;

    for (seq, result) in done_rx {
        if cancel.is_cancelled() {
            limiter.abort();
            break;
        }
        match result {
            Ok(completed) => {
                reorder.insert(seq, completed);
                let mut ready_segments = Vec::new();
                let mut last_resume = 0u64;
                let mut last_through = 0.0f64;
                let mut last_floor = None;
                let mut emitted = 0usize;
                while let Some(item) = reorder.remove(&next_emit_seq) {
                    next_emit_seq += 1;
                    emitted += 1;
                    last_resume = item.resume_sample;
                    last_through = item.through_seconds;
                    if item.vad_noise_floor_db.is_some() {
                        last_floor = item.vad_noise_floor_db;
                    }
                    if let Some(seg) = item.segment {
                        ready_segments.push(seg);
                    }
                }
                if emitted > 0 {
                    limiter.release(emitted);
                    if let Err(err) = on_batch(EnglishBatch {
                        segments: ready_segments,
                        resume_sample: last_resume,
                        through_seconds: last_through,
                        vad_noise_floor_db: last_floor,
                    }) {
                        pipeline_err = Some(err);
                        limiter.abort();
                        break;
                    }
                }
            }
            Err(err) => {
                pipeline_err = Some(err);
                limiter.abort();
                break;
            }
        }
    }

    limiter.abort();
    let producer_panicked = producer_handle.join().is_err();
    let mut worker_panicked = false;
    for h in worker_handles {
        if h.join().is_err() {
            worker_panicked = true;
        }
    }

    if let Some(err) = pipeline_err {
        return Err(err);
    }
    if let Some(err) = producer_err.lock().unwrap().take() {
        return Err(err);
    }
    if producer_panicked || worker_panicked {
        return Err("Verdandi background thread exited unexpectedly".to_string());
    }
    let expected = expected_total_seq.load(Ordering::Acquire);
    if !cancel.is_cancelled() && (next_emit_seq != expected || !reorder.is_empty()) {
        return Err(format!(
            "Verdandi transcription stopped prematurely ({next_emit_seq}/{expected} batches committed)"
        ));
    }
    Ok(())
}

/// Reads a single normalized 16 kHz mono PCM window `[start_sample, start_sample + sample_count)`
/// for acoustic CTC forced-alignment gap refinement.
#[cfg(windows)]
pub fn read_normalized_window(
    audio_path: &Path,
    start_sample: u64,
    sample_count: usize,
) -> Result<Vec<f32>, String> {
    use crate::pcm::{MonoReader, with_media_foundation};

    if sample_count == 0 {
        return Ok(Vec::new());
    }
    let mime = crate::sasayaki::audio_mime(audio_path);
    let seek_from = ((start_sample as f64 / SAMPLE_RATE as f64) - 0.5).max(0.0);
    with_media_foundation(|| {
        let mut reader = MonoReader::open(audio_path, mime, seek_from)?;
        let mut out = vec![0.0f32; sample_count];
        let mut written = 0usize;
        while written < sample_count {
            let n = reader.read_normalized(start_sample as usize + written, &mut out[written..])?;
            if n == 0 {
                break;
            }
            written += n;
        }
        out.truncate(written);
        Ok(out)
    })
    .map_err(|e| format!("Could not read acoustic window: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdandi_simd_parity_matches_scalar_reference() {
        let code = unsafe { verdandi_verify_simd_parity() };
        assert_eq!(
            code,
            1,
            "Verdandi AVX2+FMA parity check failed with code {code} on ISA {}",
            isa_name()
        );
    }

    #[test]
    fn ctc_decode_words_extracts_exact_word_start_and_end_timestamps() {
        let vocab: Vec<String> = vec![
            "<blk>", "\u{2581}", "h", "e", "l", "o", "w", "r", "d", "<unk>",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        // Frames: blk, h, h, e, l, blk, l, o, ▁, w, o, r, l, d, d
        let seq = [0, 2, 2, 3, 4, 0, 4, 5, 1, 6, 5, 7, 4, 8, 8];
        let mut log_probs = vec![-10.0f32; seq.len() * vocab.len()];
        for (t, &tok) in seq.iter().enumerate() {
            log_probs[t * vocab.len() + tok] = -0.01;
        }
        let decoded = decode_ctc_log_probs_to_words(&log_probs, seq.len(), &vocab, 20, 30, 0);
        assert_eq!(decoded.tokens, vec!["hello", " world"]);
        assert_eq!(decoded.token_offsets_ms, vec![1 * 20 + 30, 9 * 20 + 30]);
        assert_eq!(decoded.token_end_offsets_ms, vec![8 * 20 + 30, 15 * 20 + 30]);
    }

    #[test]
    fn energy_vad_respects_15s_max_segment_and_resumes_cleanly() {
        // 2s silence -> 22s speech tone -> 1s silence
        let mut pcm = vec![0.0f32; SAMPLE_RATE * 25];
        for i in (SAMPLE_RATE * 2)..(SAMPLE_RATE * 24) {
            pcm[i] = 0.25 * ((i as f32 * 0.08).sin());
        }
        let mut vad = EnglishVadSegmenter::new(
            EnglishEnergyVadScorer::new(None),
            MAX_VERDANDI_SEGMENT_MS,
        );
        let mut segments = Vec::new();
        for pos in (0..pcm.len()).step_by(SAMPLE_RATE) {
            let end = (pos + SAMPLE_RATE).min(pcm.len());
            segments.extend(vad.feed(pos as u64, &pcm[pos..end]));
        }
        segments.extend(vad.flush());
        assert!(
            segments.len() >= 2,
            "22s continuous speech must split under 15s max segment (got {})",
            segments.len()
        );
        for seg in &segments {
            let dur_ms = seg.end_ms() - seg.start_ms();
            assert!(
                dur_ms <= MAX_VERDANDI_SEGMENT_MS + 1_200,
                "segment duration {dur_ms}ms exceeded 15s bound"
            );
        }
    }

    #[test]
    fn english_transcript_store_roundtrip_and_deferred_overwrite() {
        let dir = std::env::temp_dir().join(format!(
            "belldandy-en-transcript-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(ENGLISH_TRANSCRIPT_FILE);
        let audio = dir.join("hp.m4b");
        fs::write(&audio, b"fake-audio-1").unwrap();

        let mut tr = EnglishTranscript::open(&path, 120.0, &audio).unwrap();
        assert!(!path.exists(), "open must defer writing until first append");
        tr.append_batch(
            &path,
            80_000,
            5.0,
            Some(-62.5),
            &[EnglishTranscribedSegment {
                start_ms: 500,
                end_ms: 4800,
                raw_start_ms: 600,
                raw_end_ms: 4700,
                tokens: vec!["mr".into(), " dursley".into()],
                token_times_ms: vec![700, 1100],
                token_end_times_ms: Some(vec![1000, 1800]),
            }],
        )
        .unwrap();

        let loaded = EnglishTranscript::load(&path).unwrap();
        assert_eq!(loaded.resume_sample, 80_000);
        assert_eq!(loaded.through, 5.0);
        assert_eq!(loaded.vad_noise_floor_db, Some(-62.5));
        assert_eq!(loaded.segments.len(), 1);
        assert_eq!(loaded.segments[0].tokens, vec!["mr", " dursley"]);
        assert!(loaded.matches_audio_file(&audio));

        // Same-name, same-size audio with DIFFERENT bytes must NOT match fingerprint!
        fs::write(&audio, b"fake-audio-2").unwrap();
        assert!(!loaded.matches_audio_file(&audio));
        fs::write(&audio, b"fake-audio-1").unwrap();

        // Simulate crash leaving a partial trailing JSON line, then resume and append a second batch.
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"rsmp\":99999,\"th\":9.0,\"segs\":[{\"s\":5000")
            .unwrap();
        let mut recovered = EnglishTranscript::open(&path, 120.0, &audio).unwrap();
        assert_eq!(recovered.resume_sample, 80_000);
        recovered
            .append_batch(
                &path,
                160_000,
                10.0,
                Some(-61.0),
                &[EnglishTranscribedSegment {
                    start_ms: 5000,
                    end_ms: 9500,
                    raw_start_ms: 5100,
                    raw_end_ms: 9400,
                    tokens: vec!["privet".into(), " drive".into()],
                    token_times_ms: vec![5200, 6000],
                    token_end_times_ms: Some(vec![5900, 6800]),
                }],
            )
            .unwrap();
        let reloaded = EnglishTranscript::load(&path).unwrap();
        assert_eq!(reloaded.resume_sample, 160_000);
        assert_eq!(reloaded.segments.len(), 2);

        // Corruption in the MIDDLE of the file must reject the file rather than skipping lost audio.
        let good_bytes = fs::read(&path).unwrap();
        let mut bad_mid = Vec::new();
        let mut lines = good_bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty());
        bad_mid.extend_from_slice(lines.next().unwrap());
        bad_mid.extend_from_slice(b"\n{corrupt-middle-line\n");
        bad_mid.extend_from_slice(lines.next().unwrap());
        bad_mid.push(b'\n');
        fs::write(&path, &bad_mid).unwrap();
        assert!(EnglishTranscript::load(&path).is_none());

        // Restore valid file and verify different duration opens fresh without clobbering disk.
        fs::write(&path, &good_bytes).unwrap();
        let fresh = EnglishTranscript::open(&path, 300.0, &audio).unwrap();
        assert_eq!(fresh.resume_sample, 0);
        let still_saved = EnglishTranscript::load(&path).unwrap();
        assert_eq!(still_saved.duration, 120.0);
        assert_eq!(still_saved.resume_sample, 160_000);

        fs::remove_dir_all(&dir).ok();
    }
}
