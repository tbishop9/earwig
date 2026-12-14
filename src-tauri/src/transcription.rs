use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, SystemTime};

use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use earwig_engine::encoder::Mp3Encoder;
use reqwest::blocking::{multipart, Client};
use reqwest::{redirect, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions};
use symphonia::core::errors::Error as AudioError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::settings::TranscriptionSettings;

const ENDPOINT: &str = "https://openrouter.ai/api/v1/audio/transcriptions";
const MAX_CONTEXT_CHARS: usize = 6000;
pub const NEMOTRON_MODEL: &str = "nvidia/nemotron-3.5-transcribe";
const WHOLE_RECORDING_SECONDS: f64 = 3600.0;
// Leave room for base64's 4:3 expansion and the JSON fields within 25 MB.
const MAX_INLINE_AUDIO: u64 = 18_500_000;
const LONG_PART_SECONDS: usize = 180;
/// Longest part, as a speech MP3, for recordings too long for one request.
/// 55 minutes plus overlap stays under the inline upload limit.
const LARGE_PART_SECONDS: f64 = 3300.0;
const SHORT_PART_SECONDS: usize = 90;
const PAUSE_WINDOW_SECONDS: usize = 5;
const CONCURRENT_PARTS: usize = 3;
/// Audio each part repeats from the end of the one before, so the same
/// speakers can be recognised in both and linked across parts.
const OVERLAP_SECONDS: usize = 15;
/// Shared speech needed before two parts' speaker labels are linked.
const MIN_LINK_SECONDS: f64 = 1.0;

#[derive(Default, Deserialize, Serialize)]
struct Sidecar {
    completed: Option<Run>,
    pending: Option<Run>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use earwig_engine::encoder::Mp3Encoder;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    fn recording(path: &Path, seconds: usize) -> Result<()> {
        let mut encoder = Mp3Encoder::create(path, 16_000, 2, 6.0)?;
        let silence = vec![0.0; 32_000];
        for _ in 0..seconds {
            encoder.encode(&silence)?;
        }
        encoder.finish()?;
        Ok(())
    }

    fn reply(text: &str) -> Response {
        serde_json::from_value(json!({
            "text": text,
            "segments": [{"start": 1.0, "end": 3.0, "text":text, "speaker":0}],
            "usage": {"cost": 0.01},
        }))
        .unwrap()
    }

    #[test]
    fn whole_recording_uses_one_request_and_preserves_speaker_labels() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Meeting.mp3");
        recording(&path, 2)?;
        let original = fs::read(&path)?;
        let settings = TranscriptionSettings::default();
        let requests = AtomicUsize::new(0);
        let status = Cell::new(Progress::default());
        let transcript = process(
            &path,
            &settings,
            "Jim, Glenn",
            |value| status.set(value),
            |format, bytes| {
                requests.fetch_add(1, Ordering::Relaxed);
                assert_eq!(bytes, original);
                let body = json_upload(&settings, "Jim, Glenn", format, &bytes);
                assert_eq!(body["input_audio"]["format"], "mp3");
                assert_eq!(body["provider"]["only"], json!(["morph/nvfp4"]));
                assert_eq!(body["diarize"], true);
                assert_eq!(body["keyterms"], json!(["Jim", "Glenn"]));
                Ok(reply("Hello"))
            },
        )?;
        assert_eq!(requests.into_inner(), 1);
        assert!(status.get().whole_recording && status.get().finishing);
        assert_eq!(transcript.speakers.len(), 1);
        assert_eq!(transcript.speakers[0].part, 1);

        let compressed = whole_mp3(&path, MAX_INLINE_AUDIO + 1)?.unwrap();
        assert_eq!(fs::read(&path)?, original);
        let copy = dir.path().join("Upload.mp3");
        fs::write(&copy, compressed)?;
        let mut copy = AudioChunks::open(File::open(copy)?)?;
        assert_eq!(copy.rate, 24_000);
        assert_eq!(copy.channels, 1);
        assert!((copy.next_chunk(90, 0)?.unwrap().1 - 2.0).abs() < 0.1);
        Ok(())
    }

    #[test]
    fn retries_a_failed_long_part_without_retrying_the_full_recording() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Meeting.mp3");
        recording(&path, 200)?;
        let settings = TranscriptionSettings::default();
        let whole_requests = AtomicUsize::new(0);
        let result = process(
            &path,
            &settings,
            "Jim, Glenn",
            |_| {},
            |format, bytes| {
                if matches!(format, AudioFormat::Mp3) {
                    whole_requests.fetch_add(1, Ordering::Relaxed);
                    return Err(PartRequired("OpenRouter timed out").into());
                }
                let wav = hound::WavReader::new(Cursor::new(bytes))?;
                if wav.duration() < wav.spec().sample_rate * 60 {
                    // The last 25 s plus 15 s repeated from part 1.
                    assert!(wav.duration() >= wav.spec().sample_rate * 39);
                    Ok(reply("Welcome"))
                } else {
                    assert!(wav.duration() >= wav.spec().sample_rate * 175);
                    bail!("Temporary failure")
                }
            },
        );
        assert!(result.is_err());
        assert_eq!(whole_requests.into_inner(), 1);
        assert_eq!(read(&path, &settings)?.saved_chunks, 1);

        let retried = AtomicUsize::new(0);
        let transcript = process(
            &path,
            &settings,
            "Jim, Glenn",
            |_| {},
            |format, bytes| {
                assert!(matches!(format, AudioFormat::Wav));
                let wav = hound::WavReader::new(Cursor::new(bytes))?;
                assert!(wav.duration() >= wav.spec().sample_rate * 175);
                retried.fetch_add(1, Ordering::Relaxed);
                Ok(reply("Hello"))
            },
        )?;
        assert_eq!(retried.into_inner(), 1);
        // Both parts answer "speaker 0 at 1 s". Part 2's turn falls in audio
        // part 1 already covered, so it isn't repeated.
        assert_eq!(transcript.speakers.len(), 1);
        assert_eq!(transcript.text.as_deref(), Some("[00:01] Speaker 1: Hello"));
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(sidecar_path(&path))?)?;
        let part = &saved["completed"]["chunks"][1];
        assert!((part["lead"].as_f64().unwrap() - 15.0).abs() < 0.1);
        assert!((part["offset"].as_f64().unwrap() - 160.0).abs() < 6.0);
        Ok(())
    }

    #[test]
    fn resumes_a_saved_part_and_writes_named_turns_to_markdown() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Meeting.mp3");
        recording(&path, 100)?;
        let settings = TranscriptionSettings {
            model: "openai/whisper-1".into(),
            ..TranscriptionSettings::default()
        };
        let uploads = AtomicUsize::new(0);
        let first = process(
            &path,
            &settings,
            "Jim, Priya",
            |_| {},
            |_, wav| {
                uploads.fetch_add(1, Ordering::Relaxed);
                let wav = hound::WavReader::new(Cursor::new(wav))?;
                assert_eq!(wav.spec().channels, 1);
                if wav.duration() < wav.spec().sample_rate * 20 {
                    Ok(reply("Welcome"))
                } else {
                    bail!("Temporary failure")
                }
            },
        );
        assert!(first.is_err());
        assert_eq!(uploads.into_inner(), 2);
        assert_eq!(read(&path, &settings)?.saved_chunks, 1);
        assert!(!markdown_path(&path).exists());

        // Existing checkpoints have no request plan and used 90-second parts.
        let checkpoint = sidecar_path(&path);
        let mut previous: serde_json::Value = serde_json::from_slice(&fs::read(&checkpoint)?)?;
        previous["pending"].as_object_mut().unwrap().remove("plan");
        fs::write(&checkpoint, serde_json::to_vec(&previous)?)?;

        let resumed_uploads = AtomicUsize::new(0);
        let progress = Cell::new(Progress::default());
        let result = process(
            &path,
            &settings,
            "Jim, Priya",
            |status| progress.set(status),
            |_, _| {
                resumed_uploads.fetch_add(1, Ordering::Relaxed);
                Ok(reply("Hello"))
            },
        )?;
        assert_eq!(resumed_uploads.into_inner(), 1);
        assert_eq!(progress.get().saved_parts, 2);
        assert!((progress.get().saved_seconds - 100.0).abs() < 1.0);
        assert!(progress.get().finishing);
        assert_eq!(
            result.speakers.len(),
            2,
            "speaker numbers are scoped to each part"
        );
        assert_eq!(result.cost, Some(0.02));
        assert_eq!(result.speakers[1].part, 2);
        assert!(result.speakers[1].start > 85.0);

        let names = BTreeMap::from([
            (result.speakers[0].id.clone(), "Jim".into()),
            (result.speakers[1].id.clone(), "Priya".into()),
        ]);
        save_speaker_names(&path, &settings, names)?;
        let markdown = fs::read_to_string(markdown_path(&path))?;
        assert!(markdown.contains("**[00:01] Jim:** Hello"));
        assert!(markdown.contains("Priya:** Welcome"));
        let renamed = crate::takes::rename(&path, "Handover")?;
        assert!(read(&renamed, &settings)?
            .text
            .unwrap()
            .contains("Priya: Welcome"));
        assert!(markdown_path(&renamed).is_file());
        assert!(!markdown_path(&path).exists());
        Ok(())
    }

    #[test]
    fn joins_consecutive_turns_by_the_same_speaker() {
        let turn = |start: f64, speaker: u32, text: &str| Turn {
            start,
            end: start + 2.0,
            text: text.into(),
            speaker: Some(SpeakerId::Number(speaker)),
        };
        let run = Run {
            source: Source { size: 0, modified: SystemTime::UNIX_EPOCH },
            model: "m".into(),
            language: String::new(),
            context: String::new(),
            speaker_labels: true,
            plan: RequestPlan::WholeRecording,
            chunks: vec![Some(ChunkTranscript {
                offset: 0.0,
                lead: 0.0,
                text: String::new(),
                turns: vec![
                    turn(1.0, 0, "Keep me"),
                    turn(3.0, 0, "talking."),
                    turn(5.0, 1, "Okay."),
                    turn(7.0, 0, "Right."),
                    turn(200.0, 0, "Much later."),
                ],
            })],
            cost: None,
            names: BTreeMap::new(),
            overlap: false,
        };
        assert_eq!(
            run.render(&run.speakers(), false),
            "[00:01] Speaker 1: Keep me talking.\n\n[00:05] Speaker 2: Okay.\n\n[00:07] Speaker 1: Right.\n\n[03:20] Speaker 1: Much later."
        );
    }

    #[test]
    fn long_recordings_use_the_fewest_equal_large_parts() {
        assert_eq!(large_part_seconds(63.0 * 60.0), 1890 + PAUSE_WINDOW_SECONDS);
        assert_eq!(large_part_seconds(120.0 * 60.0), 2400 + PAUSE_WINDOW_SECONDS);
        assert_eq!(large_part_seconds(3300.0), 3300 + PAUSE_WINDOW_SECONDS);
    }

    #[test]
    fn sends_a_long_recording_as_large_mp3_parts_and_falls_back_to_short_parts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Meeting.mp3");
        // Low-rate mono keeps an hour of audio quick to encode and decode.
        let mut encoder = Mp3Encoder::create(&path, 8_000, 1, 9.0)?;
        let silence = vec![0.0; 8_000 * 60];
        for _ in 0..61 {
            encoder.encode(&silence)?;
        }
        encoder.finish()?;
        let settings = TranscriptionSettings::default();

        let sizes = Mutex::new(Vec::new());
        let transcript = process(&path, &settings, "", |_| {}, |format, bytes| {
            assert!(matches!(format, AudioFormat::Mp3));
            sizes.lock().unwrap().push(bytes.len());
            Ok(reply("Hello"))
        })?;
        assert_eq!(sizes.into_inner().unwrap().len(), 2, "two ~30-minute parts");
        assert!(transcript.linked_speakers);
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(sidecar_path(&path))?)?;
        let second = &saved["completed"]["chunks"][1];
        assert!((second["lead"].as_f64().unwrap() - OVERLAP_SECONDS as f64).abs() < 0.1);
        assert!((second["offset"].as_f64().unwrap() - (1830.0 - OVERLAP_SECONDS as f64)).abs() < 10.0);

        // A provider that refuses long parts gets three-minute WAV parts instead.
        fs::remove_file(sidecar_path(&path))?;
        fs::remove_file(markdown_path(&path))?;
        let wav_parts = AtomicUsize::new(0);
        process(&path, &settings, "", |_| {}, |format, _| match format {
            AudioFormat::Mp3 => Err(PartRequired("too long").into()),
            AudioFormat::Wav => {
                wav_parts.fetch_add(1, Ordering::Relaxed);
                Ok(reply("Hello"))
            }
        })?;
        assert!(wav_parts.into_inner() >= 20);
        Ok(())
    }

    fn overlapped_run(next_turns: Vec<Turn>) -> Run {
        let turn = |start: f64, end: f64, speaker: u32, text: &str| Turn {
            start,
            end,
            text: text.into(),
            speaker: Some(SpeakerId::Number(speaker)),
        };
        Run {
            source: Source { size: 0, modified: SystemTime::UNIX_EPOCH },
            model: NEMOTRON_MODEL.into(),
            language: String::new(),
            context: String::new(),
            speaker_labels: true,
            plan: RequestPlan::LongParts,
            chunks: vec![
                // Part 1 covers 0–180 s; Jim is speaker 0, Priya speaker 1.
                Some(ChunkTranscript {
                    offset: 0.0,
                    lead: 0.0,
                    text: String::new(),
                    turns: vec![
                        turn(150.0, 160.0, 0, "Earlier."),
                        turn(166.0, 172.0, 1, "Shared words."),
                        turn(173.0, 180.0, 0, "Cut off"),
                    ],
                }),
                // Part 2 repeats 165–180 s, and numbers the voices the other way round.
                Some(ChunkTranscript {
                    offset: 165.0,
                    lead: 15.0,
                    text: String::new(),
                    turns: next_turns,
                }),
            ],
            cost: None,
            names: BTreeMap::new(),
            overlap: true,
        }
    }

    #[test]
    fn links_speakers_across_overlapping_parts_and_drops_repeated_turns() {
        let turn = |start: f64, end: f64, speaker: u32, text: &str| Turn {
            start,
            end,
            text: text.into(),
            speaker: Some(SpeakerId::Number(speaker)),
        };
        let mut run = overlapped_run(vec![
            turn(1.0, 7.0, 0, "Shared words."),
            turn(8.0, 20.0, 1, "Cut off mid sentence."),
            turn(25.0, 30.0, 0, "Later."),
        ]);
        let speakers = run.speakers();
        assert_eq!(speakers.len(), 2, "each voice is listed once");
        assert_eq!(speakers[0].label, "Speaker 1");
        assert_eq!(speakers[1].label, "Speaker 2");
        assert_eq!(
            run.render(&speakers, false),
            "[02:30] Speaker 1: Earlier.\n\n[02:46] Speaker 2: Shared words.\n\n[02:53] Speaker 1: Cut off mid sentence.\n\n[03:10] Speaker 2: Later."
        );
        run.names.insert(speakers[0].id.clone(), "Jim".into());
        run.names.insert(speakers[1].id.clone(), "Priya".into());
        let text = run.render(&run.speakers(), false);
        assert!(text.ends_with("[02:53] Jim: Cut off mid sentence.\n\n[03:10] Priya: Later."), "{text}");
    }

    #[test]
    fn keeps_unmatched_speakers_separate_and_loses_no_text() {
        let turn = |start: f64, end: f64, speaker: u32, text: &str| Turn {
            start,
            end,
            text: text.into(),
            speaker: Some(SpeakerId::Number(speaker)),
        };
        // Nobody in part 2 talks during the shared audio.
        let run = overlapped_run(vec![turn(20.0, 25.0, 0, "New voice.")]);
        let speakers = run.speakers();
        assert_eq!(speakers.len(), 3);
        assert_eq!(speakers[2].label, "Speaker 3");
        let text = run.render(&speakers, false);
        assert!(text.contains("Speaker 1: Cut off\n\n[03:05] Speaker 3: New voice."), "{text}");
    }
}

#[derive(Deserialize, Serialize)]
struct Run {
    source: Source,
    model: String,
    language: String,
    context: String,
    speaker_labels: bool,
    #[serde(default)]
    plan: RequestPlan,
    // A failed part can leave a gap when another request finishes successfully.
    chunks: Vec<Option<ChunkTranscript>>,
    cost: Option<f64>,
    names: BTreeMap<String, String>,
    /// Parts overlap and speakers are linked across them. Older runs don't.
    #[serde(default)]
    overlap: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum RequestPlan {
    #[default]
    ShortParts,
    LongParts,
    WholeRecording,
    /// A few equal MP3 parts of up to `LARGE_PART_SECONDS`.
    LargeParts,
}

/// Length of each large part: the fewest equal parts that fit, plus a little
/// room for the split to land on a pause.
fn large_part_seconds(duration: f64) -> usize {
    let parts = (duration / LARGE_PART_SECONDS).ceil().max(1.0);
    (duration / parts).ceil() as usize + PAUSE_WINDOW_SECONDS
}

fn uses_azure(model: &str) -> bool {
    model.starts_with("microsoft/mai-transcribe-2") || model == "microsoft/azure-llm-speech"
}

#[derive(Clone, Copy)]
enum AudioFormat {
    Mp3,
    Wav,
}

impl AudioFormat {
    fn extension(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Wav => "wav",
        }
    }
}

#[derive(Deserialize, Serialize)]
struct ChunkTranscript {
    /// Where this part's audio starts in the recording, including `lead`.
    offset: f64,
    /// Seconds at the start repeated from the previous part.
    #[serde(default)]
    lead: f64,
    text: String,
    turns: Vec<Turn>,
}

struct AudioPart {
    index: usize,
    offset: f64,
    lead: f64,
    duration: f64,
    wav: Vec<u8>,
}

#[derive(Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    saved_parts: usize,
    saved_seconds: f64,
    finishing: bool,
    whole_recording: bool,
}

#[derive(Deserialize, Serialize)]
struct Turn {
    start: f64,
    end: f64,
    text: String,
    speaker: Option<SpeakerId>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
enum SpeakerId {
    Number(u32),
    Label(String),
}

impl SpeakerId {
    fn key(&self, part: usize) -> String {
        match self {
            Self::Number(id) => format!("{part}:number:{id}"),
            Self::Label(label) => format!("{part}:label:{label}"),
        }
    }
}

#[derive(Deserialize, Serialize, PartialEq)]
struct Source {
    size: u64,
    modified: SystemTime,
}

impl Source {
    fn from_metadata(metadata: &Metadata) -> Result<Self> {
        Ok(Self {
            size: metadata.len(),
            modified: metadata.modified()?,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Transcript {
    context: String,
    text: Option<String>,
    model: Option<String>,
    cost: Option<f64>,
    saved_chunks: usize,
    pending: bool,
    speaker_labels: bool,
    /// Speakers are matched across parts, so each appears once.
    linked_speakers: bool,
    speakers: Vec<SpeakerSample>,
    markdown_path: Option<PathBuf>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SpeakerSample {
    id: String,
    part: usize,
    label: String,
    name: String,
    start: f64,
    end: f64,
    text: String,
}

impl Sidecar {
    fn view(&self, path: &Path, settings: &TranscriptionSettings) -> Transcript {
        let speakers = self.completed.as_ref().map_or_else(Vec::new, Run::speakers);
        Transcript {
            context: self
                .pending
                .as_ref()
                .or(self.completed.as_ref())
                .map_or_else(
                    || settings.default_context.clone(),
                    |run| run.context.clone(),
                ),
            text: self
                .completed
                .as_ref()
                .map(|run| run.render(&speakers, false)),
            model: self.completed.as_ref().map(|run| run.model.clone()),
            cost: self.completed.as_ref().and_then(|run| run.cost),
            saved_chunks: self.pending.as_ref().map_or(0, Run::saved_parts),
            pending: self.pending.is_some(),
            speaker_labels: self
                .completed
                .as_ref()
                .is_some_and(|run| run.speaker_labels),
            linked_speakers: self.completed.as_ref().is_some_and(|run| run.overlap),
            markdown_path: self
                .completed
                .as_ref()
                .map(|_| markdown_path(path))
                .filter(|path| path.is_file()),
            speakers,
        }
    }
}

impl Run {
    fn saved_parts(&self) -> usize {
        self.chunks.iter().flatten().count()
    }

    fn record(&mut self, index: usize, offset: f64, lead: f64, response: Response) {
        let cost = response.usage.as_ref().and_then(|usage| usage.cost);
        self.cost = self.cost.zip(cost).map(|(total, cost)| total + cost);
        if self.chunks.len() <= index {
            self.chunks.resize_with(index + 1, || None);
        }
        self.chunks[index] = Some(response.into_chunk(offset, lead));
    }

    /// The time span, in recording time, whose turns each part contributes.
    /// Overlapping parts hand over at a point in their shared audio, so each
    /// stretch of speech is shown once.
    fn bounds(&self) -> Vec<(f64, f64)> {
        let mut bounds = vec![(f64::NEG_INFINITY, f64::INFINITY); self.chunks.len()];
        for part in 1..self.chunks.len() {
            let (Some(prev), Some(next)) = (&self.chunks[part - 1], &self.chunks[part]) else {
                continue;
            };
            if next.lead <= 0.0 || next.turns.is_empty() {
                continue;
            }
            let cut = handover(prev, next);
            bounds[part - 1].1 = cut;
            bounds[part].0 = cut;
        }
        bounds
    }

    /// Speaker keys in later parts mapped to the key of the same voice where
    /// it first appeared, matched by who is talking during shared audio.
    fn links(&self) -> BTreeMap<String, String> {
        let mut links = BTreeMap::new();
        for part in 1..self.chunks.len() {
            let (Some(prev), Some(next)) = (&self.chunks[part - 1], &self.chunks[part]) else {
                continue;
            };
            if next.lead <= 0.0 {
                continue;
            }
            let (from, to) = (next.offset, next.offset + next.lead);
            // Seconds each pair of labels speak at the same moment.
            let mut shared: BTreeMap<(String, String), f64> = BTreeMap::new();
            for a in &prev.turns {
                let Some(sa) = &a.speaker else { continue };
                let (a0, a1) = (prev.offset + a.start, prev.offset + a.end);
                for b in &next.turns {
                    let Some(sb) = &b.speaker else { continue };
                    let (b0, b1) = (next.offset + b.start, next.offset + b.end);
                    let seconds = a1.min(b1).min(to) - a0.max(b0).max(from);
                    if seconds > 0.0 {
                        *shared.entry((sa.key(part - 1), sb.key(part))).or_default() += seconds;
                    }
                }
            }
            let mut pairs: Vec<_> = shared.into_iter().collect();
            pairs.sort_by(|x, y| y.1.total_cmp(&x.1));
            let mut used_prev = Vec::new();
            let mut used_next = Vec::new();
            for ((a, b), seconds) in pairs {
                if seconds < MIN_LINK_SECONDS || used_prev.contains(&a) || used_next.contains(&b) {
                    continue;
                }
                let root = links.get(&a).cloned().unwrap_or_else(|| a.clone());
                links.insert(b.clone(), root);
                used_prev.push(a);
                used_next.push(b);
            }
        }
        links
    }

    fn speakers(&self) -> Vec<SpeakerSample> {
        let bounds = self.bounds();
        let links = self.links();
        let mut speakers: Vec<SpeakerSample> = Vec::new();
        for (part, chunk) in self.chunks.iter().enumerate() {
            let Some(chunk) = chunk else { continue };
            let mut part_count = 0;
            for turn in &chunk.turns {
                let Some(speaker) = &turn.speaker else {
                    continue;
                };
                let at = chunk.offset + turn.start;
                if at < bounds[part].0 || at >= bounds[part].1 {
                    continue;
                }
                let id = speaker.key(part);
                let id = links.get(&id).cloned().unwrap_or(id);
                let start = chunk.offset + turn.start;
                let end = chunk.offset + turn.end.min(turn.start + 8.0);
                if let Some(sample) = speakers.iter_mut().find(|sample| sample.id == id) {
                    if end - start > sample.end - sample.start {
                        sample.start = start;
                        sample.end = end;
                        sample.text = turn.text.clone();
                    }
                } else {
                    part_count += 1;
                    // Linked runs number speakers across the whole recording.
                    let number = if self.overlap { speakers.len() + 1 } else { part_count };
                    speakers.push(SpeakerSample {
                        name: self.names.get(&id).cloned().unwrap_or_default(),
                        id,
                        part: part + 1,
                        label: format!("Speaker {number}"),
                        start,
                        end,
                        text: turn.text.clone(),
                    });
                }
            }
        }
        speakers
    }

    fn render(&self, speakers: &[SpeakerSample], markdown: bool) -> String {
        let by_id: BTreeMap<_, _> = speakers
            .iter()
            .map(|sample| (sample.id.as_str(), sample))
            .collect();
        let mut paragraphs = Vec::new();
        // Consecutive turns by the same speaker are joined into one paragraph:
        // models split turns at every pause, often mid-sentence.
        let mut current: Option<Paragraph> = None;
        let bounds = self.bounds();
        let links = self.links();
        for (part, chunk) in self.chunks.iter().enumerate() {
            let Some(chunk) = chunk else { continue };
            if chunk.turns.is_empty() {
                if !chunk.text.trim().is_empty() {
                    paragraphs.extend(current.take().map(|p| p.render(markdown)));
                    let text = chunk.text.trim();
                    paragraphs.push(if markdown {
                        escape_markdown(text)
                    } else {
                        text.to_owned()
                    });
                }
                continue;
            }
            for turn in &chunk.turns {
                let text = turn.text.trim();
                if text.is_empty() {
                    continue;
                }
                let start = chunk.offset + turn.start;
                if start < bounds[part].0 || start >= bounds[part].1 {
                    continue;
                }
                let speaker = turn.speaker.as_ref().and_then(|id| {
                    let key = id.key(part);
                    by_id.get(links.get(&key).unwrap_or(&key).as_str())
                });
                let name = match speaker {
                    Some(speaker) if !speaker.name.is_empty() => speaker.name.clone(),
                    Some(speaker) if self.chunks.len() > 1 && !self.overlap => {
                        format!("{} (part {})", speaker.label, speaker.part)
                    }
                    Some(speaker) => speaker.label.clone(),
                    None => "Unknown speaker".to_owned(),
                };
                match &mut current {
                    // Start a fresh paragraph now and then in a long monologue
                    // so timestamps stay useful for finding a spot.
                    Some(p) if p.name == name && start - p.start < PARAGRAPH_SECONDS => {
                        p.texts.push(text.to_owned());
                    }
                    _ => {
                        paragraphs.extend(current.take().map(|p| p.render(markdown)));
                        current = Some(Paragraph {
                            name,
                            start,
                            texts: vec![text.to_owned()],
                        });
                    }
                }
            }
        }
        paragraphs.extend(current.take().map(|p| p.render(markdown)));
        paragraphs.join("\n\n")
    }
}

/// Where, in recording time, `prev` stops contributing turns and `next`
/// (which repeats the end of `prev`) takes over. Prefers a moment where both
/// parts start a turn, so neither half-sentence is lost or repeated.
fn handover(prev: &ChunkTranscript, next: &ChunkTranscript) -> f64 {
    let (from, to) = (next.offset, next.offset + next.lead);
    let middle = from + next.lead / 2.0;
    let prev_starts: Vec<f64> = prev.turns.iter().map(|t| prev.offset + t.start).filter(|&t| t >= from && t <= to).collect();
    let aligned = next
        .turns
        .iter()
        .map(|t| next.offset + t.start)
        .filter(|&t| t > from + 0.5 && t < to - 0.5)
        .filter_map(|t| {
            let p = prev_starts.iter().copied().filter(|p| (p - t).abs() <= 1.0).min_by(|x, y| (x - t).abs().total_cmp(&(y - t).abs()))?;
            Some(p.min(t) - 0.05)
        })
        .min_by(|x, y| (x - middle).abs().total_cmp(&(y - middle).abs()));
    // Otherwise hand over at `next`'s first turn after the middle. A `prev`
    // turn running past it may repeat a few words, but nothing is dropped.
    aligned.unwrap_or_else(|| {
        next.turns
            .iter()
            .map(|t| next.offset + t.start)
            .filter(|&t| t >= middle)
            .min_by(f64::total_cmp)
            .unwrap_or(to)
    })
}

/// Longest stretch one speaker's paragraph covers before a new timestamp.
const PARAGRAPH_SECONDS: f64 = 120.0;

struct Paragraph {
    name: String,
    start: f64,
    texts: Vec<String>,
}

impl Paragraph {
    fn render(self, markdown: bool) -> String {
        let time = timestamp(self.start);
        let text = self.texts.join(" ");
        if markdown {
            format!("**[{time}] {}:** {}", escape_markdown(&self.name), escape_markdown(&text))
        } else {
            format!("[{time}] {}: {text}", self.name)
        }
    }
}

fn timestamp(seconds: f64) -> String {
    let seconds = seconds as u64;
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    }
}

fn escape_markdown(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('*', "\\*")
        .replace('_', "\\_")
        .replace('[', "\\[")
        .replace(']', "\\]")
        .replace('`', "\\`")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn sidecar_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".transcript.json");
    PathBuf::from(name)
}

pub fn markdown_path(path: &Path) -> PathBuf {
    path.with_extension("transcript.md")
}

fn load(path: &Path, source: &Source) -> Result<Sidecar> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Sidecar::default()),
        Err(error) => return Err(error).context("Couldn't open the transcript file"),
    };
    let mut data: Sidecar = serde_json::from_reader(io::BufReader::new(file))
        .context("Couldn't read the transcript file")?;
    data.completed = data.completed.filter(|run| &run.source == source);
    data.pending = data.pending.filter(|run| &run.source == source);
    Ok(data)
}

fn save(path: &Path, data: &Sidecar) -> Result<()> {
    let mut file =
        tempfile::NamedTempFile::new_in(path.parent().context("Missing recording folder")?)?;
    serde_json::to_writer(file.as_file_mut(), data)?;
    file.as_file().sync_all()?;
    file.persist(path)
        .context("Couldn't save the transcript file")?;
    Ok(())
}

fn write_markdown(path: &Path, run: &Run) -> Result<()> {
    let target = markdown_path(path);
    let mut file =
        tempfile::NamedTempFile::new_in(path.parent().context("Missing recording folder")?)?;
    let name = path
        .file_stem()
        .context("Missing recording name")?
        .to_string_lossy();
    let text = run.render(&run.speakers(), true);
    writeln!(file, "# {}\n\n{}", escape_markdown(&name), text)?;
    file.as_file().sync_all()?;
    file.persist(target)
        .context("Couldn't save the Markdown transcript")?;
    Ok(())
}

pub fn read(path: &Path, settings: &TranscriptionSettings) -> Result<Transcript> {
    let source = Source::from_metadata(&fs::metadata(path)?)?;
    Ok(load(&sidecar_path(path), &source)?.view(path, settings))
}

pub fn save_speaker_names(
    path: &Path,
    settings: &TranscriptionSettings,
    names: BTreeMap<String, String>,
) -> Result<Transcript> {
    let source = Source::from_metadata(&fs::metadata(path)?)?;
    let sidecar = sidecar_path(path);
    let mut data = load(&sidecar, &source)?;
    let run = data
        .completed
        .as_mut()
        .context("Transcribe the recording first")?;
    for speaker in run.speakers() {
        if let Some(name) = names.get(&speaker.id) {
            let name = name.trim();
            ensure!(
                name.chars().count() <= 80 && !name.chars().any(char::is_control),
                "Enter speaker names on one line, up to 80 characters"
            );
            run.names.insert(speaker.id, name.to_owned());
        }
    }
    save(&sidecar, &data)?;
    write_markdown(path, data.completed.as_ref().unwrap())?;
    Ok(data.view(path, settings))
}

pub fn run(
    path: &Path,
    settings: &TranscriptionSettings,
    context: String,
    key: &str,
    progress: impl Fn(Progress),
) -> Result<Transcript> {
    let context = context.trim();
    let client = Client::builder()
        .tls_backend_native()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(95))
        .redirect(redirect::Policy::none())
        .build()?;
    process(path, settings, context, progress, |format, audio| {
        upload(&client, key, settings, context, format, audio)
    })
}

fn process(
    path: &Path,
    settings: &TranscriptionSettings,
    context: &str,
    progress: impl Fn(Progress),
    transcribe: impl Fn(AudioFormat, Vec<u8>) -> Result<Response> + Sync,
) -> Result<Transcript> {
    ensure!(
        context.chars().count() <= MAX_CONTEXT_CHARS,
        "Keep transcription context under 6,000 characters"
    );
    let language = &settings.language;
    ensure!(
        language.is_empty()
            || (language.len() == 2 && language.bytes().all(|c| c.is_ascii_lowercase())),
        "Enter a two-letter transcription language code in Setup, or leave it blank"
    );

    let source =
        Source::from_metadata(&fs::metadata(path).context("Couldn't open the recording")?)?;
    let duration = crate::takes::mp3_duration(path, source.size);
    let sidecar = sidecar_path(path);
    let mut data = load(&sidecar, &source)?;
    ensure!(
        !markdown_path(path).exists() || data.completed.is_some(),
        "A Markdown file with this recording's transcript name already exists"
    );
    let resume = data.pending.as_ref().is_some_and(|run| {
        run.model == settings.model
            && run.language == *language
            && run.context == context
            && run.speaker_labels == settings.speaker_labels
    });
    if !resume {
        let plan = if uses_azure(&settings.model) || settings.model == NEMOTRON_MODEL {
            if duration.is_some_and(|seconds| seconds > WHOLE_RECORDING_SECONDS) {
                RequestPlan::LargeParts
            } else {
                RequestPlan::WholeRecording
            }
        } else {
            RequestPlan::ShortParts
        };
        data.pending = Some(Run {
            source,
            model: settings.model.clone(),
            language: language.clone(),
            context: context.to_owned(),
            speaker_labels: settings.speaker_labels,
            plan,
            chunks: Vec::new(),
            cost: Some(0.0),
            names: BTreeMap::new(),
            // Only diarizing models benefit, and their text needs turn timings
            // to drop the repeated audio.
            overlap: settings.speaker_labels && plan != RequestPlan::ShortParts,
        });
        save(&sidecar, &data)?;
    }

    let mut status = Progress {
        saved_parts: data.pending.as_ref().unwrap().saved_parts(),
        ..Progress::default()
    };
    let pending = data.pending.as_ref().unwrap();
    if pending.plan == RequestPlan::WholeRecording && status.saved_parts == 0 {
        let original_size = pending.source.size;
        if let Some(mp3) = whole_mp3(path, original_size)? {
            status.whole_recording = true;
            progress(status);
            match transcribe(AudioFormat::Mp3, mp3) {
                Ok(response) => {
                    data.pending.as_mut().unwrap().record(0, 0.0, 0.0, response);
                    save(&sidecar, &data)?;
                    status.saved_parts = 1;
                }
                Err(error) if error.is::<PartRequired>() => {}
                Err(error) => return Err(error).context("Couldn't transcribe the full recording"),
            }
        }
        if status.saved_parts == 0 {
            data.pending.as_mut().unwrap().plan = RequestPlan::LongParts;
            save(&sidecar, &data)?;
        }
    }

    if data.pending.as_ref().unwrap().plan == RequestPlan::LargeParts {
        let seconds = large_part_seconds(duration.context("Couldn't read the recording's length")?);
        match transcribe_parts(path, &sidecar, &mut data, seconds, AudioFormat::Mp3, status, &progress, &transcribe) {
            Ok(done) => status = done,
            Err(error) if error.is::<PartRequired>() => {
                // The provider won't take parts this long. Start over in short
                // parts; their boundaries don't line up with saved large ones.
                let pending = data.pending.as_mut().unwrap();
                pending.plan = RequestPlan::LongParts;
                pending.chunks.clear();
                save(&sidecar, &data)?;
                status = Progress::default();
            }
            Err(error) => return Err(error),
        }
    }

    let plan = data.pending.as_ref().unwrap().plan;
    if plan == RequestPlan::LongParts || plan == RequestPlan::ShortParts {
        status.whole_recording = false;
        let seconds = match plan {
            RequestPlan::LongParts => LONG_PART_SECONDS,
            _ => SHORT_PART_SECONDS,
        };
        status = transcribe_parts(
            path,
            &sidecar,
            &mut data,
            seconds,
            AudioFormat::Wav,
            status,
            &progress,
            &transcribe,
        )?;
    }
    status.finishing = true;
    progress(status);
    let pending = data.pending.take().unwrap();
    ensure!(
        pending.source == Source::from_metadata(&fs::metadata(path)?)?,
        "The recording changed during transcription"
    );
    data.completed = Some(pending);
    save(&sidecar, &data)?;
    write_markdown(path, data.completed.as_ref().unwrap())?;
    Ok(data.view(path, settings))
}

#[allow(clippy::too_many_arguments)]
fn transcribe_parts(
    path: &Path,
    sidecar: &Path,
    data: &mut Sidecar,
    part_seconds: usize,
    format: AudioFormat,
    mut status: Progress,
    progress: impl Fn(Progress),
    transcribe: impl Fn(AudioFormat, Vec<u8>) -> Result<Response> + Sync,
) -> Result<Progress> {
    let mut audio = AudioChunks::open(File::open(path).context("Couldn't open the recording")?)?;
    let overlap = if data.pending.as_ref().unwrap().overlap { OVERLAP_SECONDS } else { 0 };
    let mut index = 0;
    let mut offset = 0.0;
    progress(status);
    loop {
        let mut batch = Vec::with_capacity(CONCURRENT_PARTS);
        while batch.len() < CONCURRENT_PARTS {
            let next = match format {
                AudioFormat::Wav => audio.next_chunk(part_seconds, overlap)?,
                AudioFormat::Mp3 => audio.next_mp3(part_seconds, overlap)?,
            };
            let Some((wav, duration, lead)) = next else {
                break;
            };
            let part = AudioPart {
                index,
                offset: offset - lead,
                lead,
                duration,
                wav,
            };
            index += 1;
            offset += duration;
            let pending = data.pending.as_ref().unwrap();
            if pending.chunks.get(part.index).is_some_and(Option::is_some) {
                status.saved_seconds += duration;
                progress(status);
            } else {
                batch.push(part);
            }
        }
        if batch.is_empty() {
            break;
        }
        thread::scope(|scope| -> Result<()> {
            let (sender, results) = mpsc::channel();
            for part in batch {
                let sender = sender.clone();
                let transcribe = &transcribe;
                scope.spawn(move || {
                    let AudioPart {
                        index,
                        offset,
                        lead,
                        duration,
                        wav,
                    } = part;
                    let result = if wav.len() as u64 > MAX_INLINE_AUDIO {
                        Err(PartRequired("The audio part is too large to upload").into())
                    } else {
                        transcribe(format, wav)
                    }
                    .with_context(|| format!("Couldn't transcribe audio part {}", index + 1));
                    let _ = sender.send((index, offset, lead, duration, result));
                });
            }
            drop(sender);
            let mut failure = None;
            for (index, offset, lead, duration, result) in results {
                match result {
                    Ok(response) => {
                        data.pending
                            .as_mut()
                            .unwrap()
                            .record(index, offset, lead, response);
                        save(sidecar, data)?;
                        status.saved_parts += 1;
                        status.saved_seconds += duration;
                        progress(status);
                    }
                    Err(error) => {
                        failure.get_or_insert(error);
                    }
                }
            }
            failure.map_or(Ok(()), Err)
        })?;
    }
    ensure!(index > 0, "The recording contains no audio");
    Ok(status)
}

#[derive(Deserialize)]
struct Response {
    text: String,
    usage: Option<Usage>,
    segments: Option<Vec<Turn>>,
    words: Option<Vec<Word>>,
}

#[derive(Deserialize)]
struct Word {
    word: String,
    start: f64,
    end: f64,
    speaker: Option<SpeakerId>,
}

impl Response {
    fn into_chunk(self, offset: f64, lead: f64) -> ChunkTranscript {
        let mut turns = self.segments.unwrap_or_default();
        if !turns.iter().any(|turn| turn.speaker.is_some()) {
            turns.clear();
            if let Some(words) = self
                .words
                .filter(|words| words.iter().any(|word| word.speaker.is_some()))
            {
                for word in words {
                    if let Some(turn) = turns
                        .last_mut()
                        .filter(|turn| turn.speaker == word.speaker && word.start - turn.end < 1.5)
                    {
                        turn.text.push(' ');
                        turn.text.push_str(&word.word);
                        turn.end = word.end;
                    } else {
                        turns.push(Turn {
                            text: word.word,
                            start: word.start,
                            end: word.end,
                            speaker: word.speaker,
                        });
                    }
                }
            }
        }
        ChunkTranscript {
            offset,
            lead,
            text: self.text,
            turns,
        }
    }
}

#[derive(Deserialize)]
struct Usage {
    cost: Option<f64>,
}

#[derive(Debug)]
struct PartRequired(&'static str);

impl std::fmt::Display for PartRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for PartRequired {}

fn json_upload(
    settings: &TranscriptionSettings,
    context: &str,
    format: AudioFormat,
    audio: &[u8],
) -> serde_json::Value {
    let phrases: Vec<_> = context
        .split([',', '\n'])
        .map(str::trim)
        .filter(|phrase| !phrase.is_empty())
        .collect();
    let mut body = json!({
        "model": settings.model,
        "input_audio": {"data": STANDARD.encode(audio), "format": format.extension()},
        "response_format": if settings.speaker_labels { "verbose_json" } else { "json" },
    });
    if !settings.language.is_empty() {
        body["language"] = json!(settings.language);
    }
    if uses_azure(&settings.model) {
        let mut options = json!({});
        if settings.speaker_labels {
            options["diarization"] = json!({"enabled": true});
        }
        if !phrases.is_empty() {
            options["phraseList"] = json!({"phrases": phrases});
        }
        body["provider"] = json!({"options": {"azure": options}});
    } else {
        // Morph advertises diarization and keyterms for Nemotron. Its other routes
        // advertise timestamps only.
        if settings.speaker_labels || !phrases.is_empty() {
            body["provider"] = json!({"only": ["morph/nvfp4"]});
        }
        if settings.speaker_labels {
            body["diarize"] = json!(true);
        }
        if !phrases.is_empty() {
            body["keyterms"] = json!(phrases);
        }
    }
    body
}

fn upload(
    client: &Client,
    key: &str,
    settings: &TranscriptionSettings,
    context: &str,
    format: AudioFormat,
    audio: Vec<u8>,
) -> Result<Response> {
    let request = client.post(ENDPOINT).bearer_auth(key);
    let request = if uses_azure(&settings.model) || settings.model == NEMOTRON_MODEL {
        request.json(&json_upload(settings, context, format, &audio))
    } else {
        let file = multipart::Part::bytes(audio)
            .file_name("recording.wav")
            .mime_str("audio/wav")?;
        let mut form = multipart::Form::new()
            .text("model", settings.model.clone())
            .part("file", file);
        if !settings.language.is_empty() {
            form = form.text("language", settings.language.clone());
        }
        if !context.is_empty() {
            form = form.text("prompt", context.to_owned());
        }
        if settings.speaker_labels {
            form = form
                .text("response_format", "verbose_json")
                .text("diarize", "true");
        }
        request.multipart(form)
    };
    let response = request.send().map_err(|error| {
        if error.is_timeout() && !error.is_connect() {
            PartRequired("OpenRouter timed out. Try again to resume").into()
        } else {
            anyhow::anyhow!("Couldn't reach OpenRouter. Check your connection and try again")
        }
    })?;
    match response.status() {
        status if status.is_success() => response
            .json()
            .context("OpenRouter returned an unreadable transcript"),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            bail!("OpenRouter rejected the request. Check your API key and model access in Setup")
        }
        StatusCode::PAYMENT_REQUIRED => {
            bail!("Check the credit balance or spending limit on your OpenRouter account")
        }
        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => {
            Err(PartRequired("OpenRouter timed out. Try again to resume").into())
        }
        StatusCode::PAYLOAD_TOO_LARGE => {
            Err(PartRequired("OpenRouter rejected the upload size").into())
        }
        StatusCode::UNSUPPORTED_MEDIA_TYPE => {
            Err(PartRequired("The provider rejected the audio format").into())
        }
        StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY => {
            if response.status() != StatusCode::NOT_FOUND
                && response_indicates_audio_limit(response)
            {
                return Err(PartRequired(
                    "The provider rejected the recording length, size or format",
                )
                .into());
            }
            bail!("OpenRouter rejected the request. Check the model, language and context. Speaker detection requires a compatible model")
        }
        StatusCode::TOO_MANY_REQUESTS => {
            bail!("OpenRouter rate limited the request. Try again shortly to resume")
        }
        status => {
            if status.as_u16() == 524
                || (status.is_server_error() && response_indicates_audio_limit(response))
            {
                return Err(PartRequired(
                    "OpenRouter could not process the recording in one request",
                )
                .into());
            }
            bail!(
                "OpenRouter returned HTTP {}. Try again to resume",
                status.as_u16()
            )
        }
    }
}

fn response_indicates_audio_limit(response: reqwest::blocking::Response) -> bool {
    let mut body = Vec::new();
    if response.take(64 * 1024).read_to_end(&mut body).is_err() {
        return false;
    }
    let body = String::from_utf8_lossy(&body).to_ascii_lowercase();
    [
        "audio too long",
        "audio is too long",
        "maximum audio duration",
        "max audio duration",
        "audio duration exceeds",
        "file too large",
        "file is too large",
        "payload too large",
        "unsupported audio format",
        "invalid audio format",
        "context_length_exceeded",
        "processing timed out",
        "provider timed out",
        "upstream timeout",
    ]
    .iter()
    .any(|pattern| body.contains(pattern))
}

fn whole_mp3(path: &Path, original_size: u64) -> Result<Option<Vec<u8>>> {
    if original_size <= MAX_INLINE_AUDIO {
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_INLINE_AUDIO + 1)
            .read_to_end(&mut bytes)?;
        return Ok((bytes.len() as u64 <= MAX_INLINE_AUDIO).then_some(bytes));
    }

    let scratch = tempfile::tempdir().context("Couldn't prepare a temporary upload copy")?;
    let mut audio = AudioChunks::open(File::open(path)?)?;
    let mut encoder =
        Mp3Encoder::create_speech_copy(&scratch.path().join("recording.mp3"), audio.rate)?;
    let mut seconds = 0.0;
    let mut samples = Vec::with_capacity(4096);
    while let Some((wav, duration, _)) = audio.next_chunk(SHORT_PART_SECONDS, 0)? {
        seconds += duration;
        if seconds > WHOLE_RECORDING_SECONDS {
            return Ok(None);
        }
        let mut pcm = hound::WavReader::new(Cursor::new(wav))?;
        for sample in pcm.samples::<i16>() {
            samples.push(f32::from(sample?) / 32768.0);
            if samples.len() == 4096 {
                encoder.encode(&samples)?;
                samples.clear();
            }
        }
    }
    ensure!(seconds > 0.0, "The recording contains no audio");
    encoder.encode(&samples)?;
    let bytes = fs::read(encoder.finish()?)?;
    Ok((bytes.len() as u64 <= MAX_INLINE_AUDIO).then_some(bytes))
}

struct AudioChunks {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track: u32,
    channels: u16,
    rate: u32,
    /// The last few seconds of mono audio, repeated at the start of the next part.
    tail: std::collections::VecDeque<i16>,
}

impl AudioChunks {
    fn open(file: File) -> Result<Self> {
        let mut hint = Hint::new();
        hint.with_extension("mp3");
        let media = MediaSourceStream::new(Box::new(file), Default::default());
        let format = symphonia::default::get_probe()
            .format(
                &hint,
                media,
                &FormatOptions {
                    enable_gapless: true,
                    ..Default::default()
                },
                &MetadataOptions::default(),
            )
            .context("Couldn't read the recording as MP3 audio")?
            .format;
        let track = format
            .default_track()
            .context("The recording contains no audio track")?;
        let decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())?;
        let channels = track
            .codec_params
            .channels
            .context("The recording has no channel information")?
            .count() as u16;
        let rate = track
            .codec_params
            .sample_rate
            .context("The recording has no sample rate")?;
        let track = track.id;
        Ok(Self {
            format,
            decoder,
            track,
            channels,
            rate,
            tail: Default::default(),
        })
    }

    /// The next part as a mono WAV, its new audio in seconds, and the seconds
    /// of overlap from the previous part it starts with.
    fn next_chunk(&mut self, part_seconds: usize, overlap_seconds: usize) -> Result<Option<(Vec<u8>, f64, f64)>> {
        let mut wav = Cursor::new(Vec::new());
        // Diarization operates on a single stream. Downmix only the upload copy.
        let mut writer = hound::WavWriter::new(
            &mut wav,
            hound::WavSpec {
                channels: 1,
                sample_rate: self.rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )?;
        let read = self.read_part(part_seconds, overlap_seconds, |sample| Ok(writer.write_sample(sample)?))?;
        writer.finalize()?;
        Ok(read.map(|(duration, lead)| (wav.into_inner(), duration, lead)))
    }

    /// The next part as a compact mono speech MP3, like `next_chunk`.
    fn next_mp3(&mut self, part_seconds: usize, overlap_seconds: usize) -> Result<Option<(Vec<u8>, f64, f64)>> {
        let scratch = tempfile::tempdir().context("Couldn't prepare a temporary upload copy")?;
        let mut encoder = Mp3Encoder::create_speech_copy(&scratch.path().join("part.mp3"), self.rate)?;
        let mut samples = Vec::with_capacity(4096);
        let read = self.read_part(part_seconds, overlap_seconds, |sample| {
            samples.push(f32::from(sample) / 32768.0);
            if samples.len() == 4096 {
                encoder.encode(&samples)?;
                samples.clear();
            }
            Ok(())
        })?;
        let Some((duration, lead)) = read else { return Ok(None) };
        encoder.encode(&samples)?;
        let bytes = fs::read(encoder.finish()?)?;
        Ok(Some((bytes, duration, lead)))
    }

    /// Feed the next part's mono samples to `sink`: first the overlap kept
    /// from the previous part, then up to `part_seconds` of new audio, ending
    /// at a short pause near the limit when there is one. Returns the new
    /// audio and overlap in seconds, or `None` at the end of the recording.
    fn read_part(
        &mut self,
        part_seconds: usize,
        overlap_seconds: usize,
        mut sink: impl FnMut(i16) -> Result<()>,
    ) -> Result<Option<(f64, f64)>> {
        let rate = self.rate as usize;
        let keep = rate * overlap_seconds;
        let lead = self.tail.len() as f64 / rate as f64;
        for &sample in &self.tail {
            sink(sample)?;
        }
        let mut frames = 0;
        let mut quiet_frames = 0;
        let mut samples = None;
        loop {
            let packet = match self.format.next_packet() {
                Ok(packet) => packet,
                Err(AudioError::IoError(error)) if error.kind() == io::ErrorKind::UnexpectedEof => {
                    break
                }
                Err(error) => return Err(error).context("Couldn't read the recording"),
            };
            if packet.track_id() != self.track {
                continue;
            }
            let decoded = self
                .decoder
                .decode(&packet)
                .context("Couldn't decode the recording")?;
            let spec = *decoded.spec();
            let frame_count = decoded.frames();
            if frame_count == 0 {
                continue;
            }
            ensure!(
                spec.rate == self.rate && spec.channels.count() == usize::from(self.channels),
                "The recording changes audio format mid-file"
            );
            let buffer = samples
                .get_or_insert_with(|| SampleBuffer::<i16>::new(decoded.capacity() as u64, spec));
            buffer.copy_interleaved_ref(decoded);
            let mut quiet = true;
            for frame in buffer.samples().chunks_exact(usize::from(self.channels)) {
                let sample = (frame.iter().map(|&value| i32::from(value)).sum::<i32>()
                    / i32::from(self.channels)) as i16;
                sink(sample)?;
                if keep > 0 {
                    if self.tail.len() == keep {
                        self.tail.pop_front();
                    }
                    self.tail.push_back(sample);
                }
                quiet &= sample.unsigned_abs() < 256;
            }
            frames += frame_count;
            quiet_frames = if quiet { quiet_frames + frame_count } else { 0 };
            if frames >= rate * part_seconds
                || (frames >= rate * (part_seconds - PAUSE_WINDOW_SECONDS)
                    && quiet_frames >= rate / 5)
            {
                break;
            }
        }
        Ok((frames > 0).then(|| (frames as f64 / rate as f64, lead)))
    }
}
