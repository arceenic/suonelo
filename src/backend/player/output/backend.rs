//! Deep-module seam unifying native OS audio adapters and test-only virtual backends.

use super::watcher::{DeviceChangeCallback, DeviceWatcher};
use super::{OpenedOutput, OutputRequest, list_audio_devices, open_output};
#[cfg(test)]
use crate::player::SinkOpener;
use crate::player::dto::AudioDeviceDto;

pub(crate) trait OutputBackend: Send + Sync {
    fn list_devices(&self) -> Result<Vec<AudioDeviceDto>, String>;
    fn open_output(&self, req: &OutputRequest) -> Result<OpenedOutput, String>;
    fn watch_devices(&self, on_change: DeviceChangeCallback) -> Result<Box<dyn Send>, String>;
    fn reports_device_topology(&self) -> bool {
        true
    }
}

pub(crate) struct NativeOutputBackend;

impl OutputBackend for NativeOutputBackend {
    fn list_devices(&self) -> Result<Vec<AudioDeviceDto>, String> {
        list_audio_devices()
    }

    fn open_output(&self, req: &OutputRequest) -> Result<OpenedOutput, String> {
        open_output(req)
    }

    fn watch_devices(&self, on_change: DeviceChangeCallback) -> Result<Box<dyn Send>, String> {
        DeviceWatcher::start(on_change).map(|watcher| Box::new(watcher) as Box<dyn Send>)
    }
}

/// Compatibility adapter wrapping a standalone `SinkOpener` closure with no device watcher.
#[cfg(test)]
pub(crate) struct OpenerOnlyBackend(pub(crate) SinkOpener);

#[cfg(test)]
impl OutputBackend for OpenerOnlyBackend {
    fn list_devices(&self) -> Result<Vec<AudioDeviceDto>, String> {
        Ok(Vec::new())
    }

    fn open_output(&self, req: &OutputRequest) -> Result<OpenedOutput, String> {
        (self.0)(req)
    }

    fn watch_devices(&self, _on_change: DeviceChangeCallback) -> Result<Box<dyn Send>, String> {
        Ok(Box::new(()))
    }

    fn reports_device_topology(&self) -> bool {
        false
    }
}
