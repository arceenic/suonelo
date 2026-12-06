use crate::lifecycle::{Lifecycle, PowerEvent};
use gio::{DBusConnection, DBusSignalFlags, SignalSubscriptionId};
use std::sync::Arc;

pub(crate) struct Registration {
    connection: DBusConnection,
    subscription: Option<SignalSubscriptionId>,
}

impl Registration {
    pub fn new(lifecycle: Arc<Lifecycle>) -> Result<Self, String> {
        // Setup runs on GTK's main context; GIO dispatches signals on that context.
        let connection = gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE)
            .map_err(|error| format!("Could not connect to system power notifications: {error}"))?;
        let subscription = connection.signal_subscribe(
            Some("org.freedesktop.login1"),
            Some("org.freedesktop.login1.Manager"),
            Some("PrepareForSleep"),
            Some("/org/freedesktop/login1"),
            None,
            DBusSignalFlags::NONE,
            move |_, _, _, _, _, parameters| {
                if let Some((sleeping,)) = parameters.get::<(bool,)>() {
                    lifecycle.notify(if sleeping {
                        PowerEvent::Suspend
                    } else {
                        PowerEvent::Resume
                    });
                }
            },
        );
        Ok(Self {
            connection,
            subscription: Some(subscription),
        })
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(subscription) = self.subscription.take() {
            self.connection.signal_unsubscribe(subscription);
        }
    }
}
