//! Bring outside recordings into the output folder so they can be played,
//! renamed and transcribed like any take. MP3s are copied as-is; other audio
//! is decoded and re-encoded to MP3.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{bail, Context, Result};
use earwig_engine::encoder::{partial_path, Mp3Encoder};
use earwig_engine::naming::{sanitize, unique_path};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as AudioError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// Extensions we offer to import. Anything symphonia can decode with the
/// enabled features.
pub const EXTENSIONS: &[&str] = &["mp3", "wav", "m4a", "mp4", "aac", "flac", "ogg", "oga", "caf", "aif", "aiff", "mka"];

pub fn is_supported(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// Import `src` into `dir`, returning the new MP3's path. A file already in
/// `dir` is returned unchanged.
pub fn import(src: &Path, dir: &Path, vbr_quality: f32) -> Result<PathBuf> {
    if !src.is_file() {
        bail!("Not a file");
    }
    if !is_supported(src) {
        bail!("Not a supported audio file");
    }
    let is_mp3 = src.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp3"));
    if is_mp3 && src.parent().and_then(|p| fs::canonicalize(p).ok()) == fs::canonicalize(dir).ok() {
        return Ok(src.to_path_buf());
    }
    fs::create_dir_all(dir).context("Couldn't create the output folder")?;
    let stem = src.file_stem().map(|s| sanitize(&s.to_string_lossy())).filter(|s| !s.is_empty());
    let target = unique_path(dir, &format!("{}.mp3", stem.as_deref().unwrap_or("imported")));

    if is_mp3 {
        // Copy via .partial so a half-copied file never shows up in the list.
        let partial = partial_path(&target);
        let result = fs::copy(src, &partial).and_then(|_| {
            // Copies keep the source's timestamp; bump it so the import sorts first.
            File::options().write(true).open(&partial)?.set_modified(SystemTime::now())?;
            fs::rename(&partial, &target)
        });
        if let Err(e) = result {
            let _ = fs::remove_file(&partial);
            return Err(e).context("Couldn't copy the file");
        }
        return Ok(target);
    }

    let result = convert(src, &target, vbr_quality);
    if result.is_err() {
        let _ = fs::remove_file(partial_path(&target));
    }
    result.map(|_| target)
}

/// The closest rate LAME can write at or above `rate`, capped at 48 kHz.
fn mp3_rate(rate: u32) -> u32 {
    const RATES: [u32; 9] = [8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000];
    RATES.into_iter().find(|&r| r >= rate).unwrap_or(48_000)
}

fn convert(src: &Path, target: &Path, vbr_quality: f32) -> Result<()> {
    let mut hint = Hint::new();
    if let Some(ext) = src.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let media = MediaSourceStream::new(Box::new(File::open(src)?), Default::default());
    let mut format = symphonia::default::get_probe()
        .format(&hint, media, &FormatOptions { enable_gapless: true, ..Default::default() }, &MetadataOptions::default())
        .context("Couldn't read this audio format")?
        .format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)
        .context("The file contains no audio track")?;
    let track_id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .context("Couldn't decode this audio format")?;

    let mut encoder: Option<(Mp3Encoder, u32, usize)> = None;
    let mut buffer: Option<SampleBuffer<f32>> = None;
    let mut out = Vec::new();
    let mut frames = 0u64;
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(AudioError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(AudioError::ResetRequired) => break,
            Err(e) => return Err(e).context("Couldn't read the file"),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            // A corrupt packet: skip it rather than fail the whole import.
            Err(AudioError::DecodeError(_)) => continue,
            Err(e) => return Err(e).context("Couldn't decode the file"),
        };
        let spec = *decoded.spec();
        let n = decoded.frames();
        if n == 0 {
            continue;
        }
        let in_channels = spec.channels.count();
        if encoder.is_none() {
            let channels = if in_channels == 1 { 1 } else { 2 };
            let enc = Mp3Encoder::create_resampled(target, spec.rate, mp3_rate(spec.rate), channels, vbr_quality)?;
            encoder = Some((enc, spec.rate, in_channels));
        }
        let (enc, rate, channels) = encoder.as_mut().expect("set above");
        if spec.rate != *rate || in_channels != *channels {
            bail!("The file changes audio format partway through");
        }
        let buf = buffer.get_or_insert_with(|| SampleBuffer::new(decoded.capacity() as u64, spec));
        if (buf.capacity() as u64) < (decoded.capacity() * in_channels) as u64 {
            *buf = SampleBuffer::new(decoded.capacity() as u64, spec);
        }
        buf.copy_interleaved_ref(decoded);
        let samples = buf.samples();
        if in_channels <= 2 {
            enc.encode(samples)?;
        } else {
            // Surround: keep front left/right.
            out.clear();
            for f in samples.chunks_exact(in_channels) {
                out.push(f[0]);
                out.push(f[1]);
            }
            enc.encode(&out)?;
        }
        frames += n as u64;
    }
    let Some((enc, ..)) = encoder else { bail!("The file contains no audio") };
    if frames == 0 {
        bail!("The file contains no audio");
    }
    enc.finish().context("Couldn't save the MP3")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("earwig-import-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn converts_wav_to_mp3() -> Result<()> {
        let src_dir = temp_dir("wav-src");
        let out = temp_dir("wav-out");
        let src = src_dir.join("Interview part 1.wav");
        let mut w = hound::WavWriter::create(&src, hound::WavSpec { channels: 2, sample_rate: 96_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int })?;
        for i in 0..96_000 * 2 {
            let s = ((i as f32 * 0.03).sin() * 8000.0) as i16;
            w.write_sample(s)?;
            w.write_sample(s)?;
        }
        w.finalize()?;
        let mp3 = import(&src, &out, 4.0)?;
        assert_eq!(mp3.extension().unwrap(), "mp3");
        let size = fs::metadata(&mp3)?.len();
        let secs = crate::takes::mp3_duration(&mp3, size).unwrap();
        assert!((secs - 2.0).abs() < 0.1, "duration {secs}");
        // A second import doesn't overwrite the first.
        let again = import(&src, &out, 4.0)?;
        assert_ne!(again, mp3);
        fs::remove_dir_all(src_dir).ok();
        fs::remove_dir_all(out).ok();
        Ok(())
    }

    #[test]
    fn copies_mp3_and_skips_files_already_in_folder() -> Result<()> {
        let src_dir = temp_dir("mp3-src");
        let out = temp_dir("mp3-out");
        let src = src_dir.join("call.mp3");
        let mut enc = Mp3Encoder::create(&src, 16_000, 1, 6.0)?;
        enc.encode(&vec![0.0; 16_000])?;
        enc.finish()?;
        let copied = import(&src, &out, 4.0)?;
        assert_eq!(copied, out.join("call.mp3"));
        assert_eq!(fs::read(&copied)?, fs::read(&src)?);
        assert_eq!(import(&copied, &out, 4.0)?, copied);
        fs::remove_dir_all(src_dir).ok();
        fs::remove_dir_all(out).ok();
        Ok(())
    }

    #[test]
    fn rejects_unsupported_files() {
        let dir = temp_dir("bad");
        let src = dir.join("notes.txt");
        fs::write(&src, "hi").unwrap();
        assert!(import(&src, &dir, 4.0).is_err());
        let fake = dir.join("fake.wav");
        fs::write(&fake, "not audio").unwrap();
        assert!(import(&fake, &dir, 4.0).is_err());
        assert!(!dir.join("fake.mp3").exists() && !partial_path(&dir.join("fake.mp3")).exists());
        fs::remove_dir_all(dir).ok();
    }
}
