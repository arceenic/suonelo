use crate::lifecycle::{Lifecycle, PowerEvent};
use block2::RcBlock;
use objc2::{
    MainThreadMarker,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_app_kit::{
    NSWorkspace, NSWorkspaceDidWakeNotification, NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol};
use std::{ptr::NonNull, sync::Arc};

pub(crate) struct Registration {
    center: Retained<NSNotificationCenter>,
    observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}
// NotificationCenter add/removeObserver are thread safe. No AppKit views are
// retained or accessed; the observer blocks contain only a Send + Sync gate.
unsafe impl Send for Registration {}
unsafe impl Sync for Registration {}

impl Registration {
    pub fn new(lifecycle: Arc<Lifecycle>) -> Result<Self, String> {
        MainThreadMarker::new()
            .ok_or("Power notifications must be installed on the main thread.")?;
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        let mut observers = Vec::new();
        for (name, event) in unsafe {
            [
                (NSWorkspaceWillSleepNotification, PowerEvent::Suspend),
                (NSWorkspaceDidWakeNotification, PowerEvent::Resume),
            ]
        } {
            let lifecycle = lifecycle.clone();
            let block = RcBlock::new(move |_: NonNull<NSNotification>| lifecycle.notify(event));
            let observer = unsafe {
                center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block)
            };
            observers.push(observer);
        }
        Ok(Self { center, observers })
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        for observer in self.observers.drain(..) {
            let object: &AnyObject = (*observer).as_ref();
            unsafe {
                self.center.removeObserver(object);
            }
        }
    }
}
