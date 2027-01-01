//! Linux BlueZ D-Bus signal watcher and `/dev/snd` inotify hotplug watcher.

use super::{DeviceChangeCallback, DeviceChangeKind};
use gio::DBusSignalFlags;
use gio::glib::{ControlFlow, MainContext, MainLoop, Priority, idle_source_new};
use std::ffi::CString;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

const BLUEZ_SERVICE: &str = "org.bluez";
const OBJECT_MANAGER_IFACE: &str = "org.freedesktop.DBus.ObjectManager";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
const MEDIA_TRANSPORT_IFACE: &str = "org.bluez.MediaTransport1";
const DEVICE_IFACE: &str = "org.bluez.Device1";

pub(super) struct PlatformWatcher {
    bluez_loop: Option<MainLoop>,
    bluez_thread: Option<JoinHandle<()>>,
    alsa_stop_fd: Option<libc::c_int>,
    alsa_thread: Option<JoinHandle<()>>,
}

impl PlatformWatcher {
    pub(super) fn start(on_change: DeviceChangeCallback) -> Result<Self, String> {
        let (bluez_loop, bluez_thread) = start_bluez_watcher(on_change.clone());
        let (alsa_stop_fd, alsa_thread) = start_alsa_inotify_watcher(on_change);
        if bluez_thread.is_none() && alsa_thread.is_none() {
            return Err("Neither BlueZ D-Bus nor /dev/snd inotify watcher could start.".into());
        }
        Ok(Self {
            bluez_loop,
            bluez_thread,
            alsa_stop_fd,
            alsa_thread,
        })
    }
}

impl Drop for PlatformWatcher {
    fn drop(&mut self) {
        if let Some(main_loop) = self.bluez_loop.take() {
            // Queue quit onto the loop's MainContext so `drop` racing before `main_loop.run()`
            // cannot clear `is_running` prematurely and deadlock `bluez_thread.join()`.
            let ctx = main_loop.context();
            let quit = idle_source_new(None, Priority::HIGH, move || {
                main_loop.quit();
                ControlFlow::Break
            });
            let _ = quit.attach(Some(&ctx));
        }
        if let Some(handle) = self.bluez_thread.take() {
            let _ = handle.join();
        }
        if let Some(fd) = self.alsa_stop_fd.take() {
            let byte = [1_u8];
            // SAFETY: `fd` is the owned write end of the stop pipe; writing 1 byte wakes `poll`.
            unsafe {
                let _ = libc::write(fd, byte.as_ptr().cast(), 1);
                libc::close(fd);
            }
        }
        if let Some(handle) = self.alsa_thread.take() {
            let _ = handle.join();
        }
    }
}

fn start_bluez_watcher(
    on_change: DeviceChangeCallback,
) -> (Option<MainLoop>, Option<JoinHandle<()>>) {
    let (tx, rx) = mpsc::sync_channel::<Option<MainLoop>>(1);
    let Ok(thread) = thread::Builder::new()
        .name("suonelo-bt-watch".into())
        .spawn(move || bluez_watch_loop(on_change, tx))
    else {
        return (None, None);
    };
    match rx.recv() {
        Ok(Some(main_loop)) => (Some(main_loop), Some(thread)),
        _ => {
            let _ = thread.join();
            (None, None)
        }
    }
}

fn bluez_watch_loop(on_change: DeviceChangeCallback, ready: mpsc::SyncSender<Option<MainLoop>>) {
    let ctx = MainContext::new();
    let main_loop = MainLoop::new(Some(&ctx), false);
    let ready_inner = ready.clone();
    let result = ctx.with_thread_default(|| {
        let Ok(connection) = gio::bus_get_sync(gio::BusType::System, gio::Cancellable::NONE) else {
            let _ = ready_inner.send(None);
            return;
        };
        let subs = subscribe_bluez_signals(&connection, on_change);
        let _ = ready_inner.send(Some(main_loop.clone()));
        main_loop.run();
        for sub in subs {
            connection.signal_unsubscribe(sub);
        }
    });
    if result.is_err() {
        let _ = ready.send(None);
    }
}

fn subscribe_bluez_signals(
    connection: &gio::DBusConnection,
    on_change: DeviceChangeCallback,
) -> [gio::SignalSubscriptionId; 3] {
    let cb_add = on_change.clone();
    let sub_add = connection.signal_subscribe(
        Some(BLUEZ_SERVICE),
        Some(OBJECT_MANAGER_IFACE),
        Some("InterfacesAdded"),
        None,
        None,
        DBusSignalFlags::NONE,
        move |_, _, _, _, _, _| cb_add(DeviceChangeKind::TopologyChanged),
    );
    let cb_rem = on_change.clone();
    let sub_rem = connection.signal_subscribe(
        Some(BLUEZ_SERVICE),
        Some(OBJECT_MANAGER_IFACE),
        Some("InterfacesRemoved"),
        None,
        None,
        DBusSignalFlags::NONE,
        move |_, _, _, _, _, _| cb_rem(DeviceChangeKind::TopologyChanged),
    );
    let sub_props = connection.signal_subscribe(
        Some(BLUEZ_SERVICE),
        Some(PROPERTIES_IFACE),
        Some("PropertiesChanged"),
        None,
        None,
        DBusSignalFlags::NONE,
        move |_, _, _, _, _, params| {
            let iface = params
                .try_child_value(0)
                .and_then(|v| v.str().map(str::to_owned));
            if matches!(iface.as_deref(), Some(MEDIA_TRANSPORT_IFACE | DEVICE_IFACE)) {
                on_change(DeviceChangeKind::TopologyChanged);
            }
        },
    );
    [sub_add, sub_rem, sub_props]
}

fn start_alsa_inotify_watcher(
    on_change: DeviceChangeCallback,
) -> (Option<libc::c_int>, Option<JoinHandle<()>>) {
    let mut pipe_fds = [0 as libc::c_int; 2];
    // SAFETY: `pipe_fds` has space for two valid file descriptors initialized by `pipe2`.
    if unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
        return (None, None);
    }
    let read_fd = pipe_fds[0];
    let write_fd = pipe_fds[1];
    // SAFETY: `inotify_init1` accepts standard flags and returns a new fd or -1.
    let inotify_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if inotify_fd < 0 {
        close_fd(read_fd);
        close_fd(write_fd);
        return (None, None);
    }
    let Ok(snd_path) = CString::new("/dev/snd") else {
        close_fd(inotify_fd);
        close_fd(read_fd);
        close_fd(write_fd);
        return (None, None);
    };
    let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_ATTRIB;
    // SAFETY: `inotify_fd` is valid and `snd_path` is a null-terminated C string.
    if unsafe { libc::inotify_add_watch(inotify_fd, snd_path.as_ptr(), mask) } < 0 {
        close_fd(inotify_fd);
        close_fd(read_fd);
        close_fd(write_fd);
        return (None, None);
    }
    let Ok(thread) = thread::Builder::new()
        .name("suonelo-alsa-watch".into())
        .spawn(move || alsa_inotify_loop(inotify_fd, read_fd, on_change))
    else {
        close_fd(inotify_fd);
        close_fd(read_fd);
        close_fd(write_fd);
        return (None, None);
    };
    (Some(write_fd), Some(thread))
}

fn alsa_inotify_loop(
    inotify_fd: libc::c_int,
    stop_read_fd: libc::c_int,
    on_change: DeviceChangeCallback,
) {
    let mut fds = [
        libc::pollfd {
            fd: inotify_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: stop_read_fd,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut buf = [0_u8; 4096];
    loop {
        // SAFETY: `fds` holds two valid open descriptors for the duration of this loop.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if rc < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        if (fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            break;
        }
        if (fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            break;
        }
        if (fds[0].revents & libc::POLLIN) != 0 {
            let mut saw_event = false;
            loop {
                // SAFETY: `inotify_fd` is non-blocking and `buf` is 4096 writable bytes.
                let n = unsafe { libc::read(inotify_fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n > 0 {
                    saw_event = true;
                } else if n < 0
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
                {
                    continue;
                } else {
                    break;
                }
            }
            if saw_event {
                on_change(DeviceChangeKind::TopologyChanged);
            }
        }
    }
    close_fd(inotify_fd);
    close_fd(stop_read_fd);
}

fn close_fd(fd: libc::c_int) {
    // SAFETY: Caller transfers exclusive ownership of open descriptor `fd`.
    unsafe {
        libc::close(fd);
    }
}
