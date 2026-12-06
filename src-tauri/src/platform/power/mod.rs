use crate::lifecycle::Lifecycle;
use std::sync::Arc;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::Registration;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::Registration;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::Registration;

pub(crate) fn register(lifecycle: Arc<Lifecycle>) -> Result<Registration, String> {
    Registration::new(lifecycle)
}
