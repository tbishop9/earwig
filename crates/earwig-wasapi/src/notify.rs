//! `IMMNotificationClient` → engine [`DeviceEvent`]s.

use anyhow::Result;
use windows::core::{implement, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::{
    eConsole, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl, DEVICE_STATE,
};

use earwig_engine::backend::DeviceCallback;
use earwig_engine::DeviceEvent;

use crate::com::{self, pcwstr_to_string, ComGuard};

#[implement(IMMNotificationClient)]
struct Client {
    cb: DeviceCallback,
}

impl IMMNotificationClient_Impl for Client_Impl {
    fn OnDeviceStateChanged(&self, id: &PCWSTR, _state: DEVICE_STATE) -> windows::core::Result<()> {
        if let Some(id) = unsafe { pcwstr_to_string(id) } {
            (self.cb)(DeviceEvent::StateChanged { id });
        }
        Ok(())
    }
    fn OnDeviceAdded(&self, id: &PCWSTR) -> windows::core::Result<()> {
        if let Some(id) = unsafe { pcwstr_to_string(id) } {
            (self.cb)(DeviceEvent::Added { id });
        }
        Ok(())
    }
    fn OnDeviceRemoved(&self, id: &PCWSTR) -> windows::core::Result<()> {
        if let Some(id) = unsafe { pcwstr_to_string(id) } {
            (self.cb)(DeviceEvent::Removed { id });
        }
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, id: &PCWSTR) -> windows::core::Result<()> {
        if role == eConsole {
            if let Some(kind) = com::kind_of(flow) {
                (self.cb)(DeviceEvent::DefaultChanged { kind, id: unsafe { pcwstr_to_string(id) } });
            }
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

struct Registration {
    en: IMMDeviceEnumerator,
    client: IMMNotificationClient,
    _com: ComGuard,
}

// The enumerator lives in the MTA; it's safe to unregister from any thread.
unsafe impl Send for Registration {}

impl Drop for Registration {
    fn drop(&mut self) {
        unsafe {
            let _ = self.en.UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}

pub fn watch(cb: DeviceCallback) -> Result<Box<dyn Send>> {
    let com = ComGuard::new();
    let en = com::enumerator()?;
    let client: IMMNotificationClient = Client { cb }.into();
    unsafe { en.RegisterEndpointNotificationCallback(&client)? };
    Ok(Box::new(Registration { en, client, _com: com }))
}
