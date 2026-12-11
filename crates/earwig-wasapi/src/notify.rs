//! `IMMNotificationClient` → engine [`DeviceEvent`]s.

use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};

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
    events: Sender<Option<DeviceEvent>>,
}

impl IMMNotificationClient_Impl for Client_Impl {
    fn OnDeviceStateChanged(&self, id: &PCWSTR, _state: DEVICE_STATE) -> windows::core::Result<()> {
        if let Some(id) = unsafe { pcwstr_to_string(id) } {
            let _ = self.events.send(Some(DeviceEvent::StateChanged { id }));
        }
        Ok(())
    }
    fn OnDeviceAdded(&self, id: &PCWSTR) -> windows::core::Result<()> {
        if let Some(id) = unsafe { pcwstr_to_string(id) } {
            let _ = self.events.send(Some(DeviceEvent::Added { id }));
        }
        Ok(())
    }
    fn OnDeviceRemoved(&self, id: &PCWSTR) -> windows::core::Result<()> {
        if let Some(id) = unsafe { pcwstr_to_string(id) } {
            let _ = self.events.send(Some(DeviceEvent::Removed { id }));
        }
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, id: &PCWSTR) -> windows::core::Result<()> {
        if role == eConsole {
            if let Some(kind) = com::kind_of(flow) {
                let id = unsafe { pcwstr_to_string(id) };
                let _ = self.events.send(Some(DeviceEvent::DefaultChanged { kind, id }));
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
}

impl Drop for Registration {
    fn drop(&mut self) {
        unsafe {
            let _ = self.en.UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}

struct Watch {
    events: Sender<Option<DeviceEvent>>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.events.send(None);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub fn watch(cb: DeviceCallback) -> Result<Box<dyn Send>> {
    let (events, rx) = mpsc::channel();
    let (ready, started) = mpsc::channel();
    let notifications = events.clone();
    let worker = thread::Builder::new().name("earwig-device-watch".into()).spawn(move || {
        // Register and unregister on the same COM thread. Run the consumer
        // outside the WASAPI callback so emitting a UI event can never block it.
        let _com = ComGuard::new();
        let register = || -> Result<Registration> {
            let en = com::enumerator()?;
            let client: IMMNotificationClient = Client { events: notifications }.into();
            unsafe { en.RegisterEndpointNotificationCallback(&client)? };
            Ok(Registration { en, client })
        };
        let _registration = match register() {
            Ok(registration) => registration,
            Err(e) => {
                let _ = ready.send(Err(e));
                return;
            }
        };
        if ready.send(Ok(())).is_ok() {
            while let Ok(Some(event)) = rx.recv() {
                cb(event);
            }
        }
    })?;
    let guard = Watch { events, worker: Some(worker) };
    started.recv()??;
    Ok(Box::new(guard))
}
