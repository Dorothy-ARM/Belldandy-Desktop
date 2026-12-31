use std::ops::Range;
use std::path::Path;
use tokio_util::sync::CancellationToken;

#[cfg(target_os = "macos")]
pub fn measure(path: &Path, duration: f64, cancel: &CancellationToken) -> Option<Vec<Range<f64>>> {
    use std::ffi::{CString, c_char};
    use std::os::unix::ffi::OsStrExt;
    use std::thread;

    unsafe extern "C" {
        fn hoshi_audio_levels(
            path: *const c_char,
            start: usize,
            levels: *mut f32,
            count: usize,
            context: *const std::ffi::c_void,
            cancelled: extern "C" fn(*const std::ffi::c_void) -> bool,
        ) -> bool;
    }

    extern "C" fn cancelled(context: *const std::ffi::c_void) -> bool {
        unsafe { &*context.cast::<CancellationToken>() }.is_cancelled()
    }

    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let path = path.as_c_str();
    let mut levels = vec![0.0; (duration * 100.0) as usize];
    let workers = thread::available_parallelism().map_or(1, usize::from);
    let size = levels.len().div_ceil(workers).max(1);
    thread::scope(|scope| {
        let jobs: Vec<_> = levels
            .chunks_mut(size)
            .enumerate()
            .map(|(index, chunk)| {
                scope.spawn(move || unsafe {
                    hoshi_audio_levels(
                        path.as_ptr(),
                        index * size,
                        chunk.as_mut_ptr(),
                        chunk.len(),
                        std::ptr::from_ref(cancel).cast(),
                        cancelled,
                    )
                })
            })
            .collect();
        jobs.into_iter().all(|job| job.join().unwrap())
    })
    .then(|| ranges(&levels))
}

#[cfg(windows)]
pub fn measure(path: &Path, duration: f64, cancel: &CancellationToken) -> Option<Vec<Range<f64>>> {
    use std::thread;

    use crate::pcm::{measure_levels, with_media_foundation};

    let mime = crate::sasayaki::audio_mime(path);
    let mut levels = vec![0.0_f32; (duration * 100.0) as usize];
    if levels.is_empty() {
        return Some(Vec::new());
    }

    // Cap parallel Media Foundation readers to avoid disk contention while keeping
    // COM + Media Foundation initialized on each worker thread.
    let workers = thread::available_parallelism().map_or(1, usize::from).clamp(1, 4);
    let size = levels.len().div_ceil(workers).max(1);
    let ok = thread::scope(|scope| {
        let jobs: Vec<_> = levels
            .chunks_mut(size)
            .enumerate()
            .map(|(index, chunk)| {
                scope.spawn(move || {
                    with_media_foundation(|| {
                        measure_levels(path, mime, index * size, chunk, || cancel.is_cancelled())
                    })
                    .unwrap_or(false)
                })
            })
            .collect();
        jobs.into_iter().all(|job| job.join().unwrap_or(false))
    });

    ok.then(|| ranges(&levels))
}

fn ranges(levels: &[f32]) -> Vec<Range<f64>> {
    let quiet = threshold(levels.iter().map(|&x| x as f64), -125.0, 0.0, 1.0);
    let mut stretches = Vec::new();
    let mut start = None;
    for (i, &level) in levels.iter().enumerate() {
        if (level as f64) < quiet {
            start.get_or_insert(i);
        } else if let Some(from) = start.take() {
            stretches.push(from..i);
        }
    }
    if let Some(from) = start {
        stretches.push(from..levels.len());
    }
    let minimum = threshold(
        stretches.iter().map(|s| (s.len() as f64).ln()),
        0.0,
        1000_f64.ln(),
        0.05,
    )
    .exp()
    .round() as usize;
    let mut pauses = stretches
        .into_iter()
        .filter(|s| s.len() >= minimum)
        .peekable();
    let mut sounds = Vec::new();
    while let Some(pause) = pauses.next() {
        let end = pauses.peek().map_or(levels.len(), |next| next.start);
        if pause.end < end {
            sounds.push(pause.end as f64 / 100.0..end as f64 / 100.0);
        }
    }
    sounds
}

fn threshold(values: impl Iterator<Item = f64>, low: f64, high: f64, step: f64) -> f64 {
    let last = ((high - low) / step) as usize;
    let mut histogram = vec![0.0; last + 1];
    for value in values {
        histogram[(((value - low) / step) as usize).min(last)] += 1.0;
    }
    let total: f64 = histogram.iter().sum();
    let sum: f64 = histogram
        .iter()
        .enumerate()
        .map(|(i, h)| i as f64 * h)
        .sum();
    let (mut best, mut variance) = (0, -1.0);
    let (mut weight, mut weighted) = (0.0, 0.0);
    for (i, height) in histogram.into_iter().enumerate() {
        weight += height;
        weighted += i as f64 * height;
        if weight > 0.0 && weight < total {
            let delta = weighted / weight - (sum - weighted) / (total - weight);
            let score = weight * (total - weight) * delta * delta;
            if score > variance {
                best = i;
                variance = score;
            }
        }
    }
    low + (best as f64 + 0.5) * step
}
