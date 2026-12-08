//! Recent takes in the output folder.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;

use crate::transcription::{markdown_path, sidecar_path};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Take {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    /// Milliseconds since the Unix epoch.
    pub modified: u64,
    pub duration: Option<f64>,
    pub has_transcript: bool,
}

pub fn list(dir: &Path, limit: usize) -> Vec<Take> {
    let Ok(rd) = fs::read_dir(dir) else { return vec![] };
    let mut takes: Vec<Take> = rd
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let ext = path.extension()?.to_str()?.to_ascii_lowercase();
            if ext != "mp3" {
                return None;
            }
            let md = e.metadata().ok()?;
            if !md.is_file() {
                return None;
            }
            let modified = md.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64;
            Some(Take {
                name: path.file_name()?.to_string_lossy().into_owned(),
                size: md.len(),
                modified,
                duration: None,
                has_transcript: sidecar_path(&path).is_file() && markdown_path(&path).is_file(),
                path,
            })
        })
        .collect();
    takes.sort_by_key(|t| std::cmp::Reverse(t.modified));
    takes.truncate(limit);
    for t in &mut takes {
        t.duration = mp3_duration(&t.path, t.size);
    }
    takes
}

/// Duration from the Xing/Info header (what Earwig writes), else a CBR estimate.
pub fn mp3_duration(path: &Path, size: u64) -> Option<f64> {
    let mut f = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 8192];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    let mut off = 0usize;
    // Skip ID3v2.
    if buf.len() >= 10 && &buf[..3] == b"ID3" {
        let sz = ((buf[6] as usize & 0x7f) << 21)
            | ((buf[7] as usize & 0x7f) << 14)
            | ((buf[8] as usize & 0x7f) << 7)
            | (buf[9] as usize & 0x7f);
        off = 10 + sz;
    }
    // Find frame sync.
    while off + 4 <= buf.len() && !(buf[off] == 0xFF && buf[off + 1] & 0xE0 == 0xE0) {
        off += 1;
    }
    if off + 4 > buf.len() {
        return None;
    }
    let h = &buf[off..off + 4];
    let version = (h[1] >> 3) & 0x3; // 3 = MPEG1, 2 = MPEG2, 0 = MPEG2.5
    let layer = (h[1] >> 1) & 0x3; // 1 = Layer III
    let br_idx = (h[2] >> 4) as usize;
    let sr_idx = ((h[2] >> 2) & 0x3) as usize;
    if layer != 1 || sr_idx == 3 || version == 1 {
        return None;
    }
    let base_rates = [44_100u32, 48_000, 32_000];
    let rate = match version {
        3 => base_rates[sr_idx],
        2 => base_rates[sr_idx] / 2,
        _ => base_rates[sr_idx] / 4,
    } as f64;
    let spf = if version == 3 { 1152.0 } else { 576.0 };
    let window = &buf[off..];
    if let Some(p) = window.windows(4).take(200).position(|w| w == b"Xing" || w == b"Info") {
        let x = &window[p..];
        if x.len() >= 12 {
            let flags = u32::from_be_bytes([x[4], x[5], x[6], x[7]]);
            if flags & 1 != 0 {
                let frames = u32::from_be_bytes([x[8], x[9], x[10], x[11]]) as f64;
                return Some(frames * spf / rate);
            }
        }
    }
    let kbps: [u32; 16] = if version == 3 {
        [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0]
    } else {
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0]
    };
    let br = kbps[br_idx] as f64 * 1000.0;
    if br > 0.0 {
        Some((size.saturating_sub(off as u64)) as f64 * 8.0 / br)
    } else {
        None
    }
}

pub fn rename(path: &Path, new_name: &str) -> anyhow::Result<PathBuf> {
    let mut name = earwig_engine::naming::sanitize(new_name);
    if name.is_empty() {
        anyhow::bail!("Name can't be empty");
    }
    if !name.to_ascii_lowercase().ends_with(".mp3") {
        name.push_str(".mp3");
    }
    let target = path.with_file_name(&name);
    if target == path {
        return Ok(target);
    }
    if target.exists() {
        anyhow::bail!("A file called \"{name}\" already exists");
    }
    let mut moves = vec![(path.to_path_buf(), target.clone())];
    if sidecar_path(path).is_file() {
        moves.push((sidecar_path(path), sidecar_path(&target)));
        if markdown_path(path).is_file() {
            moves.push((markdown_path(path), markdown_path(&target)));
        }
    }
    if sidecar_path(&target).exists() || markdown_path(&target).exists() {
        anyhow::bail!("A transcript file already uses the name \"{name}\"");
    }
    for (index, (from, to)) in moves.iter().enumerate() {
        if let Err(error) = fs::rename(from, to) {
            for (from, to) in moves[..index].iter().rev() {
                if let Err(rollback) = fs::rename(to, from) {
                    anyhow::bail!("Couldn't rename the recording and restore its files: {error}; {rollback}");
                }
            }
            return Err(error.into());
        }
    }
    Ok(target)
}

pub fn delete(path: &Path) -> anyhow::Result<()> {
    let mut files = vec![path.to_path_buf()];
    if sidecar_path(path).is_file() {
        files.push(sidecar_path(path));
        if markdown_path(path).is_file() {
            files.push(markdown_path(path));
        }
    }
    trash::delete_all(files).map_err(|e| anyhow::anyhow!("Couldn't move to Recycle Bin: {e}"))
}
