//! Headless Earwig: list devices, record, soak test, recover.
//!
//! ```text
//! earwig-cli devices
//! earwig-cli record [--seconds N] [--mic ID|default|none] [--system ID|default|none]
//!                   [--out DIR] [--split] [--no-backup] [--status-every SECS]
//! earwig-cli watch [--seconds N]
//! earwig-cli recover [--sessions DIR] [--discard]
//! ```

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use earwig_engine::recovery;
use earwig_engine::{Backend, DeviceKind, OutputMode, Session, SessionConfig};

fn usage() -> ! {
    eprintln!(
        "usage:\n  earwig-cli devices\n  earwig-cli record [--seconds N] [--mic ID|default|none] [--system ID|default|none] [--out DIR] [--split] [--no-backup] [--status-every S]\n  earwig-cli watch [--seconds N]\n  earwig-cli recover [--sessions DIR] [--discard]"
    );
    std::process::exit(2)
}

struct Args(Vec<String>);

impl Args {
    fn flag(&mut self, name: &str) -> bool {
        if let Some(i) = self.0.iter().position(|a| a == name) {
            self.0.remove(i);
            true
        } else {
            false
        }
    }
    fn value(&mut self, name: &str) -> Option<String> {
        let i = self.0.iter().position(|a| a == name)?;
        if i + 1 >= self.0.len() {
            usage();
        }
        let v = self.0.remove(i + 1);
        self.0.remove(i);
        Some(v)
    }
    fn done(&self) -> Result<()> {
        if !self.0.is_empty() {
            bail!("unexpected arguments: {:?}", self.0);
        }
        Ok(())
    }
}

fn default_sessions_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Earwig")
        .join("sessions")
}

#[cfg(windows)]
fn backend() -> Arc<dyn Backend> {
    Arc::new(earwig_wasapi::WasapiBackend::new())
}

#[cfg(not(windows))]
fn backend() -> Arc<dyn Backend> {
    eprintln!("earwig-cli currently supports Windows only");
    std::process::exit(1)
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        usage();
    }
    let cmd = argv.remove(0);
    let mut args = Args(argv);
    match cmd.as_str() {
        "devices" => {
            args.done()?;
            for d in backend().devices()? {
                let kind = match d.kind {
                    DeviceKind::Capture => "mic ",
                    DeviceKind::Render => "play",
                };
                println!("{kind} {} {:<40} {}", if d.is_default { "*" } else { " " }, d.name, d.id);
            }
        }
        "record" => record(args)?,
        "watch" => {
            let secs: u64 = args.value("--seconds").map(|s| s.parse()).transpose()?.unwrap_or(60);
            args.done()?;
            let _guard = backend().watch(Box::new(|e| println!("{e:?}")))?;
            println!("watching device changes for {secs}s…");
            std::thread::sleep(Duration::from_secs(secs));
        }
        "recover" => {
            let dir = args.value("--sessions").map(PathBuf::from).unwrap_or_else(default_sessions_dir);
            let discard = args.flag("--discard");
            args.done()?;
            let orphans = recovery::find_orphans(&dir);
            if orphans.is_empty() {
                println!("nothing to recover in {}", dir.display());
            }
            for o in orphans {
                if discard {
                    recovery::discard(&o)?;
                    println!("discarded {}", o.dir.display());
                } else {
                    let p = recovery::recover(&o)?;
                    println!("recovered {:.1}s → {}", o.backup_seconds, p.display());
                }
            }
        }
        _ => usage(),
    }
    Ok(())
}

fn pick(v: Option<String>) -> (Option<String>, bool) {
    match v.as_deref() {
        None | Some("default") => (None, true),
        Some("none") => (None, false),
        Some(id) => (Some(id.to_string()), false),
    }
}

fn record(mut args: Args) -> Result<()> {
    let secs: f64 = args.value("--seconds").map(|s| s.parse()).transpose()?.unwrap_or(10.0);
    let (mic, follow_mic) = pick(args.value("--mic"));
    let (system, follow_sys) = pick(args.value("--system"));
    let out = args.value("--out").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    let split = args.flag("--split");
    let no_backup = args.flag("--no-backup");
    let every: f64 = args.value("--status-every").map(|s| s.parse()).transpose()?.unwrap_or(5.0);
    args.done()?;

    let cfg = SessionConfig {
        mic,
        system,
        follow_default_mic: follow_mic,
        follow_default_system: follow_sys,
        output_dir: out,
        sessions_dir: default_sessions_dir(),
        mode: if split { OutputMode::Split } else { OutputMode::Mixed },
        backup: !no_backup,
        ..Default::default()
    };
    let session = Session::start(backend(), &cfg)?;
    println!("recording {secs}s → {}", session.output_path().display());
    let start = Instant::now();
    let mut next = every;
    while start.elapsed().as_secs_f64() < secs {
        std::thread::sleep(Duration::from_millis(100));
        if start.elapsed().as_secs_f64() >= next {
            next += every;
            let st = session.status();
            let m = session.meters();
            println!(
                "{:>7.1}s  mic {:?} {:>6.1} dB ({:+.2} ms)  sys {:?} {:>6.1} dB ({:+.2} ms){}",
                st.elapsed,
                st.mic,
                db(m.mic_peak),
                st.mic_offset_ms,
                st.system,
                db(m.sys_peak),
                st.system_offset_ms,
                st.write_error.map(|e| format!("  WRITE ERROR {e}")).unwrap_or_default()
            );
        }
    }
    let take = session.stop().map_err(|e| anyhow!("{e:#}"))?;
    println!("saved {:.2}s → {}", take.seconds, take.path.display());
    Ok(())
}

fn db(x: f32) -> f32 {
    if x <= 1e-6 {
        -120.0
    } else {
        20.0 * x.log10()
    }
}
