//! Session directories and crash recovery.
//!
//! Each recording gets `<sessions_root>/<id>/` containing `session.json`
//! (metadata), `backup.wav` (crash backup) and `session.lock` (held open with
//! no sharing for the session's lifetime). A directory whose lock can be
//! opened belongs to no running process: it's an orphan from a crash.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::backup::BackupReader;
use crate::encoder::{self, partial_path};
use crate::state::OutputMode;

pub const META_FILE: &str = "session.json";
pub const BACKUP_FILE: &str = "backup.wav";
pub const LOCK_FILE: &str = "session.lock";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    pub id: String,
    pub output_path: PathBuf,
    pub started_at: String,
    pub mode: OutputMode,
    pub backup: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Orphan {
    pub dir: PathBuf,
    pub meta: SessionMeta,
    /// Seconds of audio recoverable from the backup (0 if none).
    pub backup_seconds: f64,
    /// Size of the leftover `.partial` MP3, if any.
    pub partial_bytes: u64,
}

/// Holds the session lock; dropping releases it.
pub struct SessionDir {
    pub dir: PathBuf,
    _lock: File,
}

fn open_lock(dir: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.create(true).truncate(false).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
    }
    o.open(dir.join(LOCK_FILE))
}

impl SessionDir {
    pub fn create(root: &Path, meta: &SessionMeta) -> io::Result<Self> {
        let dir = root.join(&meta.id);
        fs::create_dir_all(&dir)?;
        let lock = open_lock(&dir)?;
        #[cfg(not(windows))]
        {
            let _ = &lock; // Advisory locking not implemented off Windows.
        }
        fs::write(dir.join(META_FILE), serde_json::to_vec_pretty(meta)?)?;
        Ok(Self { dir, _lock: lock })
    }

    pub fn backup_path(&self) -> PathBuf {
        self.dir.join(BACKUP_FILE)
    }

    /// Remove the directory after a successful take.
    pub fn remove(self) -> io::Result<()> {
        let dir = self.dir.clone();
        drop(self);
        fs::remove_dir_all(dir)
    }
}

/// Find session directories not held by a live process.
pub fn find_orphans(root: &Path) -> Vec<Orphan> {
    let Ok(entries) = fs::read_dir(root) else { return vec![] };
    let mut out = vec![];
    for e in entries.flatten() {
        let dir = e.path();
        if !dir.is_dir() {
            continue;
        }
        // Lock held → session is live (this or another process).
        match open_lock(&dir) {
            Ok(f) => drop(f),
            Err(_) => continue,
        }
        let meta: SessionMeta = match fs::read(dir.join(META_FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
            Some(m) => m,
            None => {
                // No usable metadata: nothing we can recover. Clean it up.
                let _ = fs::remove_dir_all(&dir);
                continue;
            }
        };
        let backup_seconds = BackupReader::open(&dir.join(BACKUP_FILE))
            .map(|r| r.frames as f64 / r.rate.max(1) as f64)
            .unwrap_or(0.0);
        let partial_bytes = fs::metadata(partial_path(&meta.output_path)).map(|m| m.len()).unwrap_or(0);
        if backup_seconds < 0.05 && partial_bytes == 0 {
            let _ = fs::remove_dir_all(&dir);
            continue;
        }
        out.push(Orphan { dir, meta, backup_seconds, partial_bytes });
    }
    out.sort_by(|a, b| a.meta.started_at.cmp(&b.meta.started_at));
    out
}

/// Recover an orphan into an MP3 next to where the take was going.
/// Prefers the lossless backup; falls back to the partial MP3.
pub fn recover(orphan: &Orphan) -> io::Result<PathBuf> {
    let partial = partial_path(&orphan.meta.output_path);
    let dir = orphan.meta.output_path.parent().map(Path::to_path_buf).unwrap_or_default();
    let name = orphan.meta.output_path.file_name().and_then(|n| n.to_str()).unwrap_or("recovered.mp3").to_string();
    let recovered = if orphan.backup_seconds >= 0.05 {
        let mut reader = BackupReader::open(&orphan.dir.join(BACKUP_FILE))?;
        // The partial (if any) is superseded by the backup.
        let _ = fs::remove_file(&partial);
        let target = crate::naming::unique_path(&dir, &name);
        let (rate, ch) = (reader.rate, reader.channels);
        encoder::encode_all(&target, rate, ch, |buf| reader.read(48_000, buf))?
    } else {
        let target = crate::naming::unique_path(&dir, &name);
        fs::rename(&partial, &target)?;
        target
    };
    fs::remove_dir_all(&orphan.dir)?;
    Ok(recovered)
}

/// Throw an orphan away.
pub fn discard(orphan: &Orphan) -> io::Result<()> {
    let _ = fs::remove_file(partial_path(&orphan.meta.output_path));
    fs::remove_dir_all(&orphan.dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::BackupWriter;

    #[test]
    fn live_sessions_are_not_orphans_and_crashed_ones_recover() {
        let base = std::env::temp_dir().join(format!("earwig-rec-{}", std::process::id()));
        let root = base.join("sessions");
        let out = base.join("out");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&out).unwrap();
        let meta = SessionMeta {
            id: "s1".into(),
            output_path: out.join("take.mp3"),
            started_at: "2026-01-01T00:00:00".into(),
            mode: OutputMode::Mixed,
            backup: true,
        };
        let sd = SessionDir::create(&root, &meta).unwrap();
        let mut w = BackupWriter::create(&sd.backup_path(), 48_000, 2).unwrap();
        w.write(&vec![0.1; 48_000 * 2]).unwrap();
        w.checkpoint().unwrap();
        fs::write(partial_path(&meta.output_path), b"junk").unwrap();

        #[cfg(windows)]
        assert!(find_orphans(&root).is_empty(), "locked session is live");

        drop(w);
        drop(sd); // "crash": lock released, dir left behind
        let orphans = find_orphans(&root);
        assert_eq!(orphans.len(), 1);
        assert!((orphans[0].backup_seconds - 1.0).abs() < 1e-6);
        let p = recover(&orphans[0]).unwrap();
        assert_eq!(p, out.join("take.mp3"));
        assert!(p.exists());
        assert!(!partial_path(&p).exists());
        assert!(find_orphans(&root).is_empty());
        fs::remove_dir_all(base).ok();
    }
}
