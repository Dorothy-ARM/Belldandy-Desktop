use std::fs::{self, OpenOptions};
use std::io::Write;
use std::ops::Range;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::sasayaki::SasayakiToken;
use crate::sync::storage::write_atomic;

#[derive(Serialize, Deserialize)]
struct Header {
    version: u32,
    duration: f64,
    #[serde(default)]
    audio_size: Option<u64>,
    #[serde(default)]
    audio_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio_path: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Part {
    pub from: f64,
    pub to: f64,
    text: String,
    times: Vec<i64>,
    recheck: bool,
}

impl Part {
    pub fn new(from: f64, to: f64, tokens: &[SasayakiToken], recheck: bool) -> Self {
        let mut text = String::new();
        let mut times = Vec::new();
        for token in tokens {
            text.push_str(&token.text);
            let pair = [centiseconds(token.start), centiseconds(token.end)];
            for _ in token.text.chars() {
                times.extend(pair);
            }
        }
        Self {
            from,
            to,
            text,
            times,
            recheck,
        }
    }

    fn tokens(&self) -> impl Iterator<Item = SasayakiToken> + '_ {
        self.text
            .chars()
            .zip(self.times.as_chunks::<2>().0)
            .map(|(c, pair)| SasayakiToken {
                text: c.to_string(),
                start: pair[0] as f64 / 100.0,
                end: pair[1] as f64 / 100.0,
            })
    }
}

fn centiseconds(seconds: f64) -> i64 {
    (seconds * 100.0).round() as i64
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sounds {
    sound_starts: Vec<i64>,
    sound_ends: Vec<i64>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Record {
    Part(Part),
    Sounds(Sounds),
}

#[derive(Default)]
pub struct Transcript {
    pub duration: f64,
    audio_size: Option<u64>,
    pub audio_name: Option<String>,
    pub audio_path: Option<String>,
    pub through: f64,
    parts: Vec<Part>,
    pub sounds: Option<Vec<Range<f64>>>,
    persisted: bool,
    legacy_header: bool,
}

impl Transcript {
    pub fn load(path: &Path) -> Option<Self> {
        let data = fs::read(path).ok()?;
        let mut lines = data.split(|&b| b == b'\n').filter(|l| !l.is_empty());
        let header: Header = serde_json::from_slice(lines.next()?).ok()?;
        if header.version != 1 {
            return None;
        }
        let mut transcript = Self {
            duration: header.duration,
            audio_size: header.audio_size,
            audio_name: header.audio_name.clone(),
            audio_path: header.audio_path.clone(),
            persisted: true,
            legacy_header: header.audio_size.is_none() || header.audio_name.is_none(),
            ..Self::default()
        };
        for line in lines {
            match serde_json::from_slice(line) {
                Ok(Record::Part(part)) if part.times.len() == part.text.chars().count() * 2 => {
                    transcript.push(part)
                }
                Ok(Record::Sounds(s)) => {
                    transcript.sounds = Some(
                        s.sound_starts
                            .into_iter()
                            .zip(s.sound_ends)
                            .map(|(start, end)| start as f64 / 100.0..end as f64 / 100.0)
                            .collect(),
                    );
                }
                _ => {}
            }
        }
        Some(transcript)
    }

    pub fn open_fresh(duration: f64, audio: &Path) -> Result<Self, String> {
        let size = fs::metadata(audio).map_err(|e| e.to_string())?.len();
        let name = audio
            .file_name()
            .ok_or("Could not read audio")?
            .to_string_lossy()
            .into_owned();
        let audio_path_str = audio.to_string_lossy().into_owned();
        Ok(Self {
            duration,
            audio_size: Some(size),
            audio_name: Some(name),
            audio_path: Some(audio_path_str),
            ..Self::default()
        })
    }

    pub fn open(path: &Path, duration: f64, audio: &Path) -> Result<Self, String> {
        let size = fs::metadata(audio).map_err(|e| e.to_string())?.len();
        let name = audio.file_name().ok_or("Could not read audio")?.to_string_lossy().into_owned();
        let audio_path_str = audio.to_string_lossy().into_owned();
        if let Some(mut saved) = Self::load(path)
            && saved.duration == duration
            && saved.matches_audio(&name, size)
        {
            // Upgrade legacy headers only when more progress is actually saved.
            saved.audio_size = Some(size);
            saved.audio_name = Some(name);
            saved.audio_path = Some(audio_path_str);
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
        self.matches_audio(&name, meta.len())
    }

    pub fn matches_audio(&self, name: &str, size: u64) -> bool {
        self.audio_size.is_none_or(|s| s == size)
            && self.audio_name.as_deref().is_none_or(|n| n == name)
    }

    fn ensure_persisted(&mut self, path: &Path) -> Result<(), String> {
        if self.persisted && !self.legacy_header {
            return Ok(());
        }
        let mut data = line(&Header {
            version: 1,
            duration: self.duration,
            audio_size: self.audio_size,
            audio_name: self.audio_name.clone(),
            audio_path: self.audio_path.clone(),
        })?;
        if self.legacy_header {
            let old = fs::read(path).map_err(|e| e.to_string())?;
            let mut records = old.split(|&b| b == b'\n').filter(|line| !line.is_empty());
            records.next();
            for record in records {
                data.push(b'\n');
                data.extend_from_slice(record);
            }
        }
        write_atomic(path, &data).map_err(|e| e.to_string())?;
        self.persisted = true;
        self.legacy_header = false;
        Ok(())
    }

    fn push(&mut self, part: Part) {
        if !part.recheck {
            self.through = self.through.max(part.to);
        }
        self.parts.push(part);
    }

    pub fn append(&mut self, path: &Path, part: Part) -> Result<(), String> {
        self.ensure_persisted(path)?;
        append(path, &part)?;
        self.push(part);
        Ok(())
    }

    pub fn save_sounds(&mut self, path: &Path, ranges: Vec<Range<f64>>) -> Result<(), String> {
        self.ensure_persisted(path)?;
        append(
            path,
            &Sounds {
                sound_starts: ranges.iter().map(|r| centiseconds(r.start)).collect(),
                sound_ends: ranges.iter().map(|r| centiseconds(r.end)).collect(),
            },
        )?;
        self.sounds = Some(ranges);
        Ok(())
    }

    pub fn is_complete(&self) -> bool {
        self.duration > 0.0 && self.through + 1.5 >= self.duration
    }

    pub fn main_tokens(&self) -> Vec<SasayakiToken> {
        self.parts
            .iter()
            .filter(|p| !p.recheck)
            .flat_map(Part::tokens)
            .collect()
    }

    pub fn rechecks(&self) -> impl Iterator<Item = &Part> {
        self.parts.iter().filter(|p| p.recheck)
    }

    pub fn apply_rechecks(&self, tokens: &mut Vec<SasayakiToken>) {
        for part in self.rechecks().filter(|p| !p.text.is_empty()) {
            tokens.retain(|t| t.start < part.from || t.end > part.to);
            tokens.extend(part.tokens());
        }
        tokens.sort_by(|a, b| a.start.total_cmp(&b.start));
    }
}

fn line(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let mut data = vec![b'\n'];
    serde_json::to_writer(&mut data, value).map_err(|e| e.to_string())?;
    Ok(data)
}

fn append(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let data = line(value)?;
    OpenOptions::new()
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(&data))
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_resumes_and_upgrades_without_reusing_a_different_track() {
        let root = crate::profiles::TestRoot::new();
        fs::create_dir_all(&root.0).unwrap();
        let path = root.0.join("transcript.json");
        let audio = root.0.join("one.mp3");
        let other = root.0.join("two.mp3");
        fs::write(&audio, b"abc").unwrap();
        fs::write(&other, b"xyz").unwrap();
        let legacy = br#"{"version":1,"duration":90}
{"from":0,"to":10,"text":"a","times":[0,100],"recheck":false}"#;
        fs::write(&path, legacy).unwrap();
        let mut old = Transcript::open(&path, 90.0, &audio).unwrap();
        assert_eq!(old.through, 10.0);
        assert_eq!(fs::read(&path).unwrap(), legacy);
        old.append(&path, Part::new(10.0, 20.0, &[], false)).unwrap();
        assert_eq!(Transcript::open(&path, 90.0, &audio).unwrap().through, 20.0);
        assert_eq!(Transcript::open(&path, 90.0, &other).unwrap().through, 0.0);
        fs::write(&audio, b"abcd").unwrap();
        assert_eq!(Transcript::open(&path, 90.0, &audio).unwrap().through, 0.0);
        assert_eq!(Transcript::load(&path).unwrap().main_tokens()[0].text, "a");
    }

    #[test]
    fn open_defers_disk_write_until_first_append() {
        let dir = std::env::temp_dir().join(format!(
            "belldandy-transcript-test-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sasayaki_transcript.json");

        let audio = dir.join("audio.m4b");
        fs::write(&audio, b"audio").unwrap();
        let mut fresh = Transcript::open(&path, 120.0, &audio).unwrap();
        assert!(!path.exists(), "open must not create an empty file before writing");
        fresh
            .append(
                &path,
                Part::new(
                    0.0,
                    5.0,
                    &[SasayakiToken {
                        text: "あ".into(),
                        start: 0.5,
                        end: 1.0,
                    }],
                    false,
                ),
            )
            .unwrap();
        assert!(path.exists());

        // Switching to a different audio duration must not wipe the old file if transcription never writes.
        let different = Transcript::open(&path, 240.0, &audio).unwrap();
        assert_eq!(different.through, 0.0);
        let preserved = Transcript::load(&path).unwrap();
        assert_eq!(preserved.duration, 120.0);
        assert_eq!(preserved.through, 5.0);

        fs::remove_dir_all(&dir).ok();
    }
}
