use super::render::{render_one, return_slots, session_mut};
use super::{
    AcceptedOutput, Measurements, Operation, OutputHandle, OutputRequest, Reply, Session,
    SinkOpener,
};
use crate::player::control::ControlSignal;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

struct Context {
    tx: mpsc::Sender<Operation>,
    opener: SinkOpener,
    control: Arc<ControlSignal>,
    sequence: Arc<AtomicU64>,
    volume: Arc<AtomicU32>,
}

pub(super) fn owner_loop(
    rx: mpsc::Receiver<Operation>,
    tx: mpsc::Sender<Operation>,
    opener: SinkOpener,
    control: Arc<ControlSignal>,
    sequence: Arc<AtomicU64>,
    volume: Arc<AtomicU32>,
) {
    let context = Context {
        tx,
        opener,
        control,
        sequence,
        volume,
    };
    let mut active: Option<Session> = None;
    loop {
        while let Ok(operation) = rx.try_recv() {
            if !handle(operation, &mut active, &context) {
                return;
            }
            if let Some(cur) = active.as_ref() {
                cur.measurements.publish(cur.opened.sink.measurement());
            }
        }
        let Some(cur) = active.as_mut() else {
            thread::park();
            continue;
        };
        if !cur.running || context.control.cancelled.load(Ordering::Acquire) {
            thread::park();
            continue;
        }
        match render_one(cur, &context.volume, &context.control) {
            Ok(true) => {}
            Ok(false) => park_idle_render(cur),
            Err(error) => {
                *cur.measurements
                    .error
                    .lock()
                    .expect("output measurement error mutex poisoned") = Some(error);
                cur.running = false;
            }
        }
    }
}

fn park_idle_render(cur: &Session) {
    cur.measurements.publish(cur.opened.sink.measurement());
    if cur
        .measurements
        .read()
        .downstream_queue_frames
        .is_some_and(|frames| frames > 0)
    {
        thread::park_timeout(Duration::from_millis(5));
    } else {
        thread::park();
    }
}

fn handle(operation: Operation, active: &mut Option<Session>, context: &Context) -> bool {
    match operation {
        Operation::Shutdown => {
            if let Some(mut cur) = active.take() {
                let _ = cur.opened.sink.close();
            }
            return false;
        }
        Operation::Open {
            request,
            epoch,
            reply,
        } => open(active, request, epoch, reply, context),
        Operation::Bind {
            session,
            pipe,
            reply,
        } => {
            let _ = reply.send(session_mut(active, session).map(|cur| cur.pipe = Some(pipe)));
        }
        Operation::Pause { session, reply } => {
            let _ = reply.send(session_mut(active, session).and_then(|cur| {
                cur.running = false;
                measured(cur, |cur| cur.opened.sink.pause())
            }));
        }
        Operation::Resume { session, reply } => handle_resume(active, session, reply),
        Operation::Flush {
            session,
            token,
            reply,
        } => handle_flush(active, session, token, reply),
        Operation::Drain { session, reply } => {
            let _ = reply.send(
                session_mut(active, session)
                    .and_then(|cur| measured(cur, |cur| drain(cur, context))),
            );
        }
        Operation::Close { session, reply } => handle_close(active, session, reply),
        Operation::ReleaseAll { reply } => {
            let result = active
                .take()
                .map_or(Ok(()), |mut cur| cur.opened.sink.close());
            let _ = reply.send(result);
        }
    }
    true
}

fn handle_resume(active: &mut Option<Session>, session: u64, reply: Reply<()>) {
    let result = session_mut(active, session).and_then(|cur| {
        cur.running = true;
        measured(cur, |cur| {
            if cur.activated {
                cur.opened.sink.resume()
            } else {
                cur.activated = true;
                Ok(())
            }
        })
    });
    let _ = reply.send(result);
}

fn handle_flush(
    active: &mut Option<Session>,
    session: u64,
    token: crate::player::blocks::TransportToken,
    reply: Reply<()>,
) {
    let result = session_mut(active, session).and_then(|cur| {
        measured(cur, |cur| {
            cur.opened.sink.fade_out()?;
            cur.running = false;
            return_slots(cur)?;
            cur.token = Some(token);
            cur.opened.sink.flush()
        })
    });
    let _ = reply.send(result);
}

fn handle_close(active: &mut Option<Session>, session: u64, reply: Reply<()>) {
    let result = if active.as_ref().is_some_and(|cur| cur.id == session) {
        let mut cur = active.take().expect("matching output session");
        cur.opened.sink.close()
    } else {
        Ok(())
    };
    let _ = reply.send(result);
}

fn measured(
    cur: &mut Session,
    transition: impl FnOnce(&mut Session) -> Result<(), String>,
) -> Result<(), String> {
    let result = transition(cur);
    cur.measurements.publish(cur.opened.sink.measurement());
    result
}

fn open(
    active: &mut Option<Session>,
    request: OutputRequest,
    epoch: u64,
    reply: Reply<AcceptedOutput>,
    context: &Context,
) {
    let result = (|| {
        if let Some(mut old) = active.take() {
            old.opened.sink.close()?;
        }
        if context.sequence.load(Ordering::Acquire) != epoch {
            return Err("Transport operation superseded.".into());
        }
        let mut opened = (context.opener)(&request)?;
        if context.sequence.load(Ordering::Acquire) != epoch {
            return Err("Transport operation superseded.".into());
        }
        opened.sink.attach_control(context.control.clone());
        opened.sink.attach_gain(context.volume.clone());
        let id = opened.signal_path.session.as_ref().map_or(0, |s| s.id);
        let measurements = Arc::new(Measurements::new());
        measurements.publish(opened.sink.measurement());
        let accepted = AcceptedOutput {
            signal_path: opened.signal_path.clone(),
            volume_control: opened.volume_control.clone(),
            initial_volume: opened.initial_volume,
            external_volume: opened.external_volume.clone(),
            sink: OutputHandle {
                tx: context.tx.clone(),
                thread: thread::current(),
                session: id,
                measurements: measurements.clone(),
            },
        };
        *active = Some(Session {
            opened,
            id,
            pipe: None,
            pending: None,
            token: None,
            running: false,
            activated: false,
            measurements,
        });
        Ok(accepted)
    })();
    if reply.send(result).is_err() {
        active.take();
    }
}

fn drain(cur: &mut Session, context: &Context) -> Result<(), String> {
    while !context.control.cancelled.load(Ordering::Acquire)
        && (cur.pending.is_some()
            || cur
                .pipe
                .as_ref()
                .is_some_and(|pipe| !pipe.blocks.is_empty()))
    {
        if !render_one(cur, &context.volume, &context.control)? {
            thread::park_timeout(Duration::from_millis(2));
        }
    }
    if context.control.cancelled.load(Ordering::Acquire) {
        return Ok(());
    }
    cur.opened.sink.drain(&context.control.cancelled)
}
