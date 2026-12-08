use std::collections::BTreeMap;
use std::fs::{self, File, Metadata};
use std::io::{self, Cursor, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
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
// Even at the highest MP3 sample rate, these PCM uploads fit the request size limit.
const CHUNK_SECONDS: usize = 90;
const PAUSE_WINDOW_SECONDS: usize = 5;

#[derive(Default, Deserialize, Serialize)]
struct Sidecar {
    completed: Option<Run>,
    pending: Option<Run>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use earwig_engine::encoder::Mp3Encoder;

    #[test]
    fn resumes_a_saved_part_and_writes_named_turns_to_markdown() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Meeting.mp3");
        let mut encoder = Mp3Encoder::create(&path, 16_000, 2, 6.0)?;
        let silence = vec![0.0; 32_000];
        for _ in 0..100 {
            encoder.encode(&silence)?;
        }
        encoder.finish()?;

        let settings = TranscriptionSettings::default();
        let reply = |text: &str| {
            serde_json::from_value::<Response>(json!({
                "text": text,
                "segments": [{"start": 1.0, "end": 3.0, "text":text, "speaker":0}],
                "usage": {"cost": 0.01},
            }))
            .unwrap()
        };
        let mut uploads = 0;
        let first = process(
            &path,
            &settings,
            "Jim, Priya",
            |_| {},
            |wav| {
                uploads += 1;
                let wav = hound::WavReader::new(Cursor::new(wav))?;
                assert_eq!(wav.spec().channels, 1);
                if uploads == 1 {
                    Ok(reply("Hello"))
                } else {
                    bail!("Temporary failure")
                }
            },
        );
        assert!(first.is_err());
        assert_eq!(uploads, 2);
        assert_eq!(read(&path, &settings)?.saved_chunks, 1);
        assert!(!markdown_path(&path).exists());

        let mut resumed_uploads = 0;
        let result = process(
            &path,
            &settings,
            "Jim, Priya",
            |_| {},
            |_| {
                resumed_uploads += 1;
                Ok(reply("Welcome"))
            },
        )?;
        assert_eq!(resumed_uploads, 1);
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
}

#[derive(Deserialize, Serialize)]
struct Run {
    source: Source,
    model: String,
    language: String,
    context: String,
    speaker_labels: bool,
    chunks: Vec<ChunkTranscript>,
    cost: Option<f64>,
    names: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
struct ChunkTranscript {
    offset: f64,
    text: String,
    turns: Vec<Turn>,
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
            saved_chunks: self.pending.as_ref().map_or(0, |run| run.chunks.len()),
            pending: self.pending.is_some(),
            speaker_labels: self
                .completed
                .as_ref()
                .is_some_and(|run| run.speaker_labels),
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
    fn speakers(&self) -> Vec<SpeakerSample> {
        let mut speakers: Vec<SpeakerSample> = Vec::new();
        for (part, chunk) in self.chunks.iter().enumerate() {
            let mut part_count = 0;
            for turn in &chunk.turns {
                let Some(speaker) = &turn.speaker else {
                    continue;
                };
                let id = speaker.key(part);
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
                    speakers.push(SpeakerSample {
                        name: self.names.get(&id).cloned().unwrap_or_default(),
                        id,
                        part: part + 1,
                        label: format!("Speaker {part_count}"),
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
        for (part, chunk) in self.chunks.iter().enumerate() {
            if chunk.turns.is_empty() {
                if !chunk.text.trim().is_empty() {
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
                if turn.text.trim().is_empty() {
                    continue;
                }
                let time = timestamp(chunk.offset + turn.start);
                let speaker = turn
                    .speaker
                    .as_ref()
                    .and_then(|id| by_id.get(id.key(part).as_str()));
                let name = match speaker {
                    Some(speaker) if !speaker.name.is_empty() => speaker.name.clone(),
                    Some(speaker) if self.chunks.len() > 1 => {
                        format!("{} (part {})", speaker.label, speaker.part)
                    }
                    Some(speaker) => speaker.label.clone(),
                    None => "Unknown speaker".to_owned(),
                };
                let text = turn.text.trim();
                if markdown {
                    paragraphs.push(format!(
                        "**[{time}] {}:** {}",
                        escape_markdown(&name),
                        escape_markdown(text)
                    ));
                } else {
                    paragraphs.push(format!("[{time}] {name}: {text}"));
                }
            }
        }
        paragraphs.join("\n\n")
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
    progress: impl Fn(usize),
) -> Result<Transcript> {
    let context = context.trim();
    let client = Client::builder()
        .tls_backend_native()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(95))
        .redirect(redirect::Policy::none())
        .build()?;
    process(path, settings, context, progress, |wav| {
        upload(&client, key, settings, context, wav)
    })
}

fn process(
    path: &Path,
    settings: &TranscriptionSettings,
    context: &str,
    progress: impl Fn(usize),
    mut transcribe: impl FnMut(Vec<u8>) -> Result<Response>,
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

    let file = File::open(path).context("Couldn't open the recording")?;
    let source = Source::from_metadata(&file.metadata()?)?;
    let mut audio = AudioChunks::open(file)?;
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
        data.pending = Some(Run {
            source,
            model: settings.model.clone(),
            language: language.clone(),
            context: context.to_owned(),
            speaker_labels: settings.speaker_labels,
            chunks: Vec::new(),
            cost: Some(0.0),
            names: BTreeMap::new(),
        });
        save(&sidecar, &data)?;
    }

    let mut index = 0;
    let mut offset = 0.0;
    progress(data.pending.as_ref().unwrap().chunks.len());
    while let Some((wav, duration)) = audio.next_chunk()? {
        index += 1;
        let start = offset;
        offset += duration;
        let pending = data.pending.as_mut().unwrap();
        if index <= pending.chunks.len() {
            continue;
        }
        let response =
            transcribe(wav).with_context(|| format!("Couldn't transcribe audio part {index}"))?;
        let cost = response.usage.as_ref().and_then(|usage| usage.cost);
        pending.cost = pending.cost.zip(cost).map(|(total, cost)| total + cost);
        pending.chunks.push(response.into_chunk(start));
        save(&sidecar, &data)?;
        progress(index);
    }
    ensure!(index > 0, "The recording contains no audio");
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
    fn into_chunk(self, offset: f64) -> ChunkTranscript {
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
            text: self.text,
            turns,
        }
    }
}

#[derive(Deserialize)]
struct Usage {
    cost: Option<f64>,
}

fn upload(
    client: &Client,
    key: &str,
    settings: &TranscriptionSettings,
    context: &str,
    wav: Vec<u8>,
) -> Result<Response> {
    let request = client.post(ENDPOINT).bearer_auth(key);
    let request = if settings.model.starts_with("microsoft/mai-transcribe-2")
        || settings.model == "microsoft/azure-llm-speech"
    {
        // Azure's fast-transcription API takes phrases and a nested diarization setting.
        let phrases: Vec<_> = context
            .split([',', '\n'])
            .map(str::trim)
            .filter(|phrase| !phrase.is_empty())
            .collect();
        let mut options = json!({});
        if settings.speaker_labels {
            options["diarization"] = json!({"enabled": true});
        }
        if !phrases.is_empty() {
            options["phraseList"] = json!({"phrases": phrases});
        }
        let mut body = json!({
            "model": settings.model,
            "input_audio": {"data": STANDARD.encode(wav), "format": "wav"},
            "response_format": if settings.speaker_labels { "verbose_json" } else { "json" },
            "provider": {"options": {"azure": options}},
        });
        if !settings.language.is_empty() {
            body["language"] = json!(settings.language);
        }
        request.json(&body)
    } else {
        let file = multipart::Part::bytes(wav)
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
        if error.is_timeout() {
            anyhow::anyhow!("OpenRouter timed out. Try again to resume")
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
        StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY => {
            bail!("OpenRouter rejected the request. Check the model, language and context. Speaker detection requires a compatible model")
        }
        StatusCode::TOO_MANY_REQUESTS => {
            bail!("OpenRouter rate limited the request. Try again shortly to resume")
        }
        status => bail!(
            "OpenRouter returned HTTP {}. Try again to resume",
            status.as_u16()
        ),
    }
}

struct AudioChunks {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track: u32,
    channels: u16,
    rate: u32,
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
        })
    }

    fn next_chunk(&mut self) -> Result<Option<(Vec<u8>, f64)>> {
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
        let mut frames = 0;
        let mut quiet_frames = 0;
        let mut samples = None;
        let rate = self.rate as usize;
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
                writer.write_sample(sample)?;
                quiet &= sample.unsigned_abs() < 256;
            }
            frames += frame_count;
            quiet_frames = if quiet { quiet_frames + frame_count } else { 0 };
            if frames >= rate * CHUNK_SECONDS
                || (frames >= rate * (CHUNK_SECONDS - PAUSE_WINDOW_SECONDS)
                    && quiet_frames >= rate / 5)
            {
                break;
            }
        }
        writer.finalize()?;
        Ok((frames > 0).then(|| (wav.into_inner(), frames as f64 / rate as f64)))
    }
}
