use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::JoinHandle;

use anyhow::{anyhow, Context, Result};
use tracing::{debug, warn};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    IAudioCaptureClient, IAudioClient, IAudioRenderClient, AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, DEVICE_STATE_ACTIVE, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::KernelStreaming::KSDATAFORMAT_SUBTYPE_PCM;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::{CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, WaitForSingleObject,
};

use earwig_engine::backend::DeviceCallback;
use earwig_engine::source::{downmix, SourceSink};
use earwig_engine::{Backend, DeviceInfo, DeviceKind, PendingCapture, RunningStream, StreamFormat};

use crate::com::{self, ComGuard};

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// Shared-mode buffer: 200 ms is plenty; we drain every few ms.
const BUFFER_HNS: i64 = 2_000_000;

pub struct WasapiBackend {
    qpc_freq: i64,
}

impl WasapiBackend {
    pub fn new() -> Self {
        let mut f = 0i64;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut f);
        }
        Self { qpc_freq: f.max(1) }
    }
}

impl Default for WasapiBackend {
    fn default() -> Self {
        Self::new()
    }
}

/// Run COM work on a fresh MTA thread so callers can be on any apartment.
fn on_mta<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    std::thread::spawn(move || {
        let _com = ComGuard::new();
        f()
    })
    .join()
    .map_err(|_| anyhow!("COM worker panicked"))?
}

impl Backend for WasapiBackend {
    fn devices(&self) -> Result<Vec<DeviceInfo>> {
        on_mta(|| {
            let en = com::enumerator()?;
            let mut out = vec![];
            for kind in [DeviceKind::Capture, DeviceKind::Render] {
                let def = com::default_id(&en, kind);
                let coll = unsafe { en.EnumAudioEndpoints(com::flow(kind), DEVICE_STATE_ACTIVE)? };
                let n = unsafe { coll.GetCount()? };
                for i in 0..n {
                    let dev = unsafe { coll.Item(i)? };
                    let id = com::device_id(&dev)?;
                    out.push(DeviceInfo {
                        is_default: def.as_deref() == Some(id.as_str()),
                        name: com::friendly_name(&dev),
                        id,
                        kind,
                    });
                }
            }
            Ok(out)
        })
    }

    fn default_device(&self, kind: DeviceKind) -> Result<Option<String>> {
        on_mta(move || Ok(com::default_id(&com::enumerator()?, kind)))
    }

    fn now(&self) -> i64 {
        let mut c = 0i64;
        unsafe {
            let _ = QueryPerformanceCounter(&mut c);
        }
        (c as i128 * 10_000_000 / self.qpc_freq as i128) as i64
    }

    fn open_capture(&self, kind: DeviceKind, device_id: &str) -> Result<Box<dyn PendingCapture>> {
        Ok(Box::new(Capture::open(kind, device_id)?))
    }

    fn open_keepalive(&self, device_id: &str) -> Result<Box<dyn RunningStream>> {
        Ok(Box::new(KeepAlive::open(device_id)?))
    }

    fn watch(&self, callback: DeviceCallback) -> Result<Box<dyn Send>> {
        crate::notify::watch(callback)
    }
}

// ---------------------------------------------------------------- formats

#[derive(Debug, Clone, Copy, PartialEq)]
enum SampleType {
    F32,
    I16,
    I24,
    I32,
}

#[derive(Debug, Clone, Copy)]
struct Format {
    rate: u32,
    channels: u16,
    block_align: usize,
    sample: SampleType,
}

unsafe fn parse_format(p: *const WAVEFORMATEX) -> Result<Format> {
    let wf = p.read_unaligned();
    let tag = wf.wFormatTag;
    let bits = wf.wBitsPerSample;
    let channels = wf.nChannels;
    let rate = wf.nSamplesPerSec;
    let block_align = wf.nBlockAlign as usize;
    let sub = if tag == WAVE_FORMAT_EXTENSIBLE {
        let ext = (p as *const WAVEFORMATEXTENSIBLE).read_unaligned();
        let g: GUID = ext.SubFormat;
        if g == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
            WAVE_FORMAT_IEEE_FLOAT
        } else if g == KSDATAFORMAT_SUBTYPE_PCM {
            WAVE_FORMAT_PCM
        } else {
            return Err(anyhow!("unsupported sub-format {g:?}"));
        }
    } else {
        tag
    };
    let sample = match (sub, bits) {
        (WAVE_FORMAT_IEEE_FLOAT, 32) => SampleType::F32,
        (WAVE_FORMAT_PCM, 16) => SampleType::I16,
        (WAVE_FORMAT_PCM, 24) => SampleType::I24,
        (WAVE_FORMAT_PCM, 32) => SampleType::I32,
        _ => return Err(anyhow!("unsupported format: tag {sub}, {bits} bits")),
    };
    Ok(Format { rate, channels, block_align, sample })
}

#[inline]
unsafe fn read_sample(p: *const u8, t: SampleType) -> f32 {
    match t {
        SampleType::F32 => (p as *const f32).read_unaligned(),
        SampleType::I16 => (p as *const i16).read_unaligned() as f32 / 32768.0,
        SampleType::I24 => {
            let v = (*p as i32) | ((*p.add(1) as i32) << 8) | ((*p.add(2) as i8 as i32) << 16);
            v as f32 / 8_388_608.0
        }
        SampleType::I32 => (p as *const i32).read_unaligned() as f32 / 2_147_483_648.0,
    }
}

// ---------------------------------------------------------------- threads

struct Event(HANDLE);
unsafe impl Send for Event {}
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Mmcss(HANDLE);
impl Mmcss {
    fn pro_audio() -> Option<Self> {
        let mut idx = 0u32;
        let name: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
        unsafe { AvSetMmThreadCharacteristicsW(PCWSTR(name.as_ptr()), &mut idx).ok().map(Mmcss) }
    }
}
impl Drop for Mmcss {
    fn drop(&mut self) {
        unsafe {
            let _ = AvRevertMmThreadCharacteristics(self.0);
        }
    }
}

struct Running {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl RunningStream for Running {
    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RunningStream::stop(self);
    }
}

// ---------------------------------------------------------------- capture

struct Capture {
    format: StreamFormat,
    start_tx: mpsc::Sender<SourceSink>,
    started_rx: mpsc::Receiver<Result<()>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

struct Opened {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: Event,
    format: Format,
}

fn open_capture_client(kind: DeviceKind, id: &str) -> Result<Opened> {
    let en = com::enumerator()?;
    let dev = com::device_by_id(&en, id)?;
    unsafe {
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).map_err(com::explain)?;
        let mix = client.GetMixFormat().map_err(com::explain)?;
        let parsed = parse_format(mix);
        let mut flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
        if kind == DeviceKind::Render {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        let init = client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_HNS, 0, mix, None);
        CoTaskMemFree(Some(mix as *const _));
        let format = parsed?;
        init.map_err(com::explain)?;
        let event = Event(CreateEventW(None, false, false, None)?);
        client.SetEventHandle(event.0)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        Ok(Opened { client, capture, event, format })
    }
}

impl Capture {
    fn open(kind: DeviceKind, id: &str) -> Result<Self> {
        let (fmt_tx, fmt_rx) = mpsc::channel::<Result<StreamFormat>>();
        let (start_tx, start_rx) = mpsc::channel::<SourceSink>();
        let (started_tx, started_rx) = mpsc::channel::<Result<()>>();
        let stop = Arc::new(AtomicBool::new(false));
        let id_owned = id.to_string();
        let stop2 = stop.clone();
        let name = match kind {
            DeviceKind::Capture => "earwig-capture-mic",
            DeviceKind::Render => "earwig-capture-loopback",
        };
        let thread = std::thread::Builder::new().name(name.into()).spawn(move || {
            let _com = ComGuard::new();
            let opened = match open_capture_client(kind, &id_owned) {
                Ok(o) => o,
                Err(e) => {
                    let _ = fmt_tx.send(Err(e));
                    return;
                }
            };
            let f = opened.format;
            let _ = fmt_tx.send(Ok(StreamFormat { rate: f.rate, channels: f.channels }));
            let Ok(sink) = start_rx.recv() else { return };
            if let Err(e) = unsafe { opened.client.Start() } {
                let _ = started_tx.send(Err(com::explain(e)));
                return;
            }
            let _ = started_tx.send(Ok(()));
            capture_loop(&opened, sink, &stop2);
            unsafe {
                let _ = opened.client.Stop();
            }
        })?;
        let format = fmt_rx
            .recv()
            .map_err(|_| anyhow!("capture thread exited"))?
            .with_context(|| format!("opening {}", if kind == DeviceKind::Capture { "microphone" } else { "loopback" }))?;
        Ok(Capture { format, start_tx, started_rx, stop, thread: Some(thread) })
    }
}

impl PendingCapture for Capture {
    fn format(&self) -> StreamFormat {
        self.format
    }

    fn start(mut self: Box<Self>, sink: SourceSink) -> Result<Box<dyn RunningStream>> {
        self.start_tx.send(sink).map_err(|_| anyhow!("capture thread exited"))?;
        self.started_rx.recv().map_err(|_| anyhow!("capture thread exited"))??;
        Ok(Box::new(Running { stop: self.stop.clone(), thread: self.thread.take() }))
    }
}

fn capture_loop(o: &Opened, mut sink: SourceSink, stop: &AtomicBool) {
    let _mmcss = Mmcss::pro_audio();
    let f = o.format;
    let ch = (f.channels as usize).clamp(1, 8);
    let bytes_per_sample = f.block_align / f.channels.max(1) as usize;
    while !stop.load(Ordering::Acquire) {
        // Timeout covers devices/drivers that don't signal the event.
        let w = unsafe { WaitForSingleObject(o.event.0, 20) };
        let _ = w == WAIT_OBJECT_0;
        loop {
            let size = match unsafe { o.capture.GetNextPacketSize() } {
                Ok(n) => n,
                Err(e) => {
                    if com::is_device_gone(&e) {
                        sink.mark_lost();
                        return;
                    }
                    0
                }
            };
            if size == 0 {
                break;
            }
            let mut data: *mut u8 = std::ptr::null_mut();
            let mut frames = 0u32;
            let mut flags = 0u32;
            let mut qpc = 0u64;
            let r = unsafe { o.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc)) };
            if let Err(e) = r {
                if com::is_device_gone(&e) {
                    sink.mark_lost();
                    return;
                }
                break;
            }
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
            let disc = flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
            let time = if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0 { None } else { Some(qpc as i64) };
            let base = data as *const u8;
            sink.write_packet(frames as usize, time, disc, silent, |i| {
                let mut s = [0f32; 8];
                let fp = unsafe { base.add(i * f.block_align) };
                for (c, slot) in s.iter_mut().enumerate().take(ch) {
                    *slot = unsafe { read_sample(fp.add(c * bytes_per_sample), f.sample) };
                }
                downmix(&s[..ch])
            });
            if let Err(e) = unsafe { o.capture.ReleaseBuffer(frames) } {
                if com::is_device_gone(&e) {
                    sink.mark_lost();
                    return;
                }
            }
        }
    }
}

// ---------------------------------------------------------------- keep-alive

struct KeepAlive;

impl KeepAlive {
    fn open(id: &str) -> Result<Running> {
        let (tx, rx) = mpsc::channel::<Result<()>>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let id = id.to_string();
        let thread = std::thread::Builder::new().name("earwig-keepalive".into()).spawn(move || {
            let _com = ComGuard::new();
            let setup = || -> Result<(IAudioClient, IAudioRenderClient, u32, Event)> {
                let en = com::enumerator()?;
                let dev = com::device_by_id(&en, &id)?;
                unsafe {
                    let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).map_err(com::explain)?;
                    let mix = client.GetMixFormat()?;
                    let r = client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                        BUFFER_HNS,
                        0,
                        mix,
                        None,
                    );
                    CoTaskMemFree(Some(mix as *const _));
                    r.map_err(com::explain)?;
                    let event = Event(CreateEventW(None, false, false, None)?);
                    client.SetEventHandle(event.0)?;
                    let render: IAudioRenderClient = client.GetService()?;
                    let size = client.GetBufferSize()?;
                    render.GetBuffer(size)?;
                    render.ReleaseBuffer(size, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                    client.Start()?;
                    Ok((client, render, size, event))
                }
            };
            let (client, render, size, event) = match setup() {
                Ok(x) => {
                    let _ = tx.send(Ok(()));
                    x
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            while !stop2.load(Ordering::Acquire) {
                unsafe { WaitForSingleObject(event.0, 50) };
                let pad = match unsafe { client.GetCurrentPadding() } {
                    Ok(p) => p,
                    Err(e) => {
                        debug!("keep-alive ended: {e}");
                        break;
                    }
                };
                let n = size.saturating_sub(pad);
                if n > 0 {
                    unsafe {
                        if render.GetBuffer(n).is_ok() {
                            let _ = render.ReleaseBuffer(n, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
                        }
                    }
                }
            }
            unsafe {
                let _ = client.Stop();
            }
        })?;
        match rx.recv() {
            Ok(Ok(())) => Ok(Running { stop, thread: Some(thread) }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                warn!("keep-alive thread exited early");
                Err(anyhow!("keep-alive thread exited"))
            }
        }
    }
}
