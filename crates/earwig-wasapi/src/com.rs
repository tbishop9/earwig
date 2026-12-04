//! Small COM / Win32 helpers.

use anyhow::{anyhow, Result};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, EDataFlow, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_RESOURCES_INVALIDATED,
    AUDCLNT_E_SERVICE_NOT_RUNNING,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};

use earwig_engine::DeviceKind;

/// Initialises COM (MTA) for the current thread for the guard's lifetime.
pub struct ComGuard(bool);

impl ComGuard {
    pub fn new() -> Self {
        // S_FALSE (already initialised) still needs a balancing CoUninitialize;
        // RPC_E_CHANGED_MODE (thread is STA) doesn't, and COM still works.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ComGuard(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

pub fn enumerator() -> Result<IMMDeviceEnumerator> {
    Ok(unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? })
}

pub fn flow(kind: DeviceKind) -> EDataFlow {
    match kind {
        DeviceKind::Capture => eCapture,
        DeviceKind::Render => eRender,
    }
}

pub fn kind_of(flow: EDataFlow) -> Option<DeviceKind> {
    if flow == eCapture {
        Some(DeviceKind::Capture)
    } else if flow == eRender {
        Some(DeviceKind::Render)
    } else {
        None
    }
}

pub unsafe fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

pub unsafe fn pcwstr_to_string(p: &PCWSTR) -> Option<String> {
    if p.is_null() {
        None
    } else {
        p.to_string().ok()
    }
}

pub fn device_id(dev: &IMMDevice) -> Result<String> {
    unsafe { Ok(take_pwstr(dev.GetId()?)) }
}

pub fn friendly_name(dev: &IMMDevice) -> String {
    unsafe {
        let Ok(store) = dev.OpenPropertyStore(STGM_READ) else { return "Unknown device".into() };
        let Ok(pv) = store.GetValue(&PKEY_Device_FriendlyName) else { return "Unknown device".into() };
        match PropVariantToStringAlloc(&pv) {
            Ok(s) => take_pwstr(s),
            Err(_) => "Unknown device".into(),
        }
    }
}

pub fn device_by_id(en: &IMMDeviceEnumerator, id: &str) -> Result<IMMDevice> {
    let h = HSTRING::from(id);
    unsafe { en.GetDevice(&h).map_err(|e| anyhow!("device not found ({e})")) }
}

pub fn default_id(en: &IMMDeviceEnumerator, kind: DeviceKind) -> Option<String> {
    unsafe { en.GetDefaultAudioEndpoint(flow(kind), eConsole).ok().and_then(|d| device_id(&d).ok()) }
}

/// Turn common WASAPI failures into something a person can act on.
pub fn explain(e: windows::core::Error) -> anyhow::Error {
    let code = e.code();
    let msg = if code == AUDCLNT_E_DEVICE_IN_USE {
        "the device is in use in exclusive mode by another app"
    } else if code == AUDCLNT_E_DEVICE_INVALIDATED || code == AUDCLNT_E_RESOURCES_INVALIDATED {
        "the device was disconnected or disabled"
    } else if code == AUDCLNT_E_SERVICE_NOT_RUNNING {
        "the Windows Audio service is not running"
    } else {
        return anyhow!("{e}");
    };
    anyhow!("{msg} ({:#010x})", code.0 as u32)
}

pub fn is_device_gone(e: &windows::core::Error) -> bool {
    let c = e.code();
    c == AUDCLNT_E_DEVICE_INVALIDATED || c == AUDCLNT_E_RESOURCES_INVALIDATED || c == AUDCLNT_E_SERVICE_NOT_RUNNING
}
