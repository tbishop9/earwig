//! Output file naming.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};

/// `YYYY-MM-DD_HHMMSS_recording.mp3`
pub fn take_file_name(at: DateTime<Local>, ext: &str) -> String {
    format!("{}_recording.{ext}", at.format("%Y-%m-%d_%H%M%S"))
}

/// `dir/name`, or `dir/stem (2).ext` etc. if something (including a
/// `.partial`) already exists there.
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let p = Path::new(name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("recording").to_string();
    let ext = p.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
    let taken = |c: &Path| c.exists() || crate::encoder::partial_path(c).exists();
    let first = dir.join(name);
    if !taken(&first) {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|c| !taken(c))
        .expect("unbounded")
}

/// Replace characters Windows doesn't allow in file names.
pub fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() { '_' } else { c })
        .collect();
    s.trim().trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn name_format() {
        let t = Local.with_ymd_and_hms(2026, 3, 9, 7, 5, 2).unwrap();
        assert_eq!(take_file_name(t, "mp3"), "2026-03-09_070502_recording.mp3");
    }

    #[test]
    fn unique() {
        let dir = std::env::temp_dir().join(format!("earwig-name-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(unique_path(&dir, "a.mp3"), dir.join("a.mp3"));
        std::fs::write(dir.join("a.mp3"), b"").unwrap();
        std::fs::write(dir.join("a (2).mp3.partial"), b"").unwrap();
        assert_eq!(unique_path(&dir, "a.mp3"), dir.join("a (3).mp3"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn sanitizes() {
        assert_eq!(sanitize(" a/b:c? "), "a_b_c_");
        assert_eq!(sanitize("x..."), "x");
    }
}
