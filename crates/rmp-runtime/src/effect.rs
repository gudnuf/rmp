//! Effect bookkeeping shared by the actor (`Core`) and `TestCore`: the registry of running effects, the
//! mailbox messages, and spawning an effect future as a catch site.

use crate::app::App;
use crate::clock::{Clock, Timestamp};
use crate::cx::EffectCx;
use crate::id::EffectId;
use crate::mailbox::Mailbox;
use crate::panic::{Captured, CatchUnwind, Fault};
use serde::Serialize;
use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    Foreground,
    Daemon,
}

pub(crate) enum Outcome {
    Done,
    Panicked(Captured),
    Aborted,
}

pub(crate) enum Msg<A: App> {
    Action(A::Action),
    /// An event and the effect that sent it. The effect's own state travels with the event, so a cancel
    /// is honoured even after the effect has finished and left the registry.
    Event(Option<std::sync::Arc<EffectShared>>, A::Event),
    EffectDone(EffectId, Outcome),
    /// A panic caught on a caller thread (`ingest`); the actor runs the fault procedure.
    Fault(Fault),
    /// A `subscribe` made from inside a listener callback; the actor installs it once that callback has
    /// returned (subscribing in place would deadlock on the listener slot).
    Subscribe(Arc<dyn crate::core_impl::Listener<A::State>>),
    Shutdown,
}

/// What effects need to reach the core: its mailbox, a "stopped" flag (closed or faulted) and its clock.
pub(crate) struct Port<A: App> {
    pub mailbox: Arc<Mailbox<Msg<A>>>,
    pub stopped: AtomicBool,
    pub clock: Clock,
}

impl<A: App> Port<A> {
    pub(crate) fn new(clock: Clock) -> Self {
        Port {
            mailbox: Arc::new(Mailbox::new()),
            stopped: AtomicBool::new(false),
            clock,
        }
    }
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

/// Per-effect state the effect's own handle can see.
pub(crate) struct EffectShared {
    pub id: EffectId,
    cancelled: AtomicBool,
    notify: tokio::sync::Notify,
    /// A panic inside `EffectCx::blocking`, carried to the catch site of the effect future.
    pub blocking_panic: Mutex<Option<Captured>>,
}

impl EffectShared {
    pub(crate) fn new(id: EffectId) -> Self {
        EffectShared {
            id,
            cancelled: AtomicBool::new(false),
            notify: tokio::sync::Notify::new(),
            blocking_panic: Mutex::new(None),
        }
    }
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
    pub(crate) async fn cancelled(&self) {
        loop {
            let n = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            n.await;
        }
    }
}

pub(crate) struct Entry {
    pub kind: EffectKind,
    pub name: String,
    pub started: Timestamp,
    pub shared: Arc<EffectShared>,
    pub abort: Option<tokio::task::AbortHandle>,
}

#[derive(Clone, Debug, Serialize)]
pub struct EffectSummary {
    pub id: u64,
    pub kind: EffectKind,
    pub name: String,
    pub age_ms: u64,
    pub cancelled: bool,
}

#[derive(Default)]
pub(crate) struct Registry {
    map: Mutex<BTreeMap<EffectId, Entry>>,
    /// Finished effects whose `EffectCx` is still held somewhere (a clone moved to a thread), so a later
    /// `cancel` still silences them. Pruned as the clones drop.
    finished: Mutex<BTreeMap<EffectId, std::sync::Weak<EffectShared>>>,
}

impl Registry {
    pub(crate) fn insert(&self, id: EffectId, entry: Entry) {
        crate::lock(&self.map).insert(id, entry);
    }

    pub(crate) fn remove(&self, id: EffectId) -> Option<Entry> {
        let e = crate::lock(&self.map).remove(&id)?;
        let mut fin = crate::lock(&self.finished);
        fin.retain(|_, w| w.strong_count() > 0);
        // The registry's own Arc is in `e`; more than one strong ref means a sender is still alive.
        if Arc::strong_count(&e.shared) > 1 {
            fin.insert(id, Arc::downgrade(&e.shared));
        }
        Some(e)
    }

    /// Cancel at once; returns the task's abort handle (for the grace timer) and the effect's name.
    pub(crate) fn cancel(
        &self,
        id: EffectId,
    ) -> Option<(Option<tokio::task::AbortHandle>, String)> {
        let map = crate::lock(&self.map);
        let Some(e) = map.get(&id) else {
            // Already finished: silence any sender that outlived it; nothing left to abort.
            if let Some(s) = crate::lock(&self.finished)
                .get(&id)
                .and_then(|w| w.upgrade())
                && !s.is_cancelled()
            {
                s.cancel();
            }
            return None;
        };
        if e.shared.is_cancelled() {
            return None;
        }
        e.shared.cancel();
        Some((e.abort.clone(), e.name.clone()))
    }

    /// Cancel and abort everything, with no grace (fault, shutdown, restart).
    pub(crate) fn abort_all(&self) {
        let map = crate::lock(&self.map);
        for e in map.values() {
            e.shared.cancel();
            if let Some(a) = &e.abort {
                a.abort();
            }
        }
    }

    pub(crate) fn clear(&self) {
        crate::lock(&self.map).clear();
        crate::lock(&self.finished).clear();
    }

    /// Foreground effects that are still running and not cancelled. "Idle" needs this to be zero.
    pub(crate) fn foreground_active(&self) -> usize {
        crate::lock(&self.map)
            .values()
            .filter(|e| e.kind == EffectKind::Foreground && !e.shared.is_cancelled())
            .count()
    }

    pub(crate) fn summaries(&self, now: Timestamp) -> Vec<EffectSummary> {
        crate::lock(&self.map)
            .iter()
            .map(|(id, e)| EffectSummary {
                id: id.0,
                kind: e.kind,
                name: e.name.clone(),
                age_ms: now.saturating_sub(e.started),
                cancelled: e.shared.is_cancelled(),
            })
            .collect()
    }
}

#[allow(clippy::too_many_arguments)]
/// Spawn `fut` as effect `id` on `handle`. The future runs as a catch site; when it ends (normally, by
/// panic, or by abort) an `EffectDone` message goes to the mailbox, after any events it sent.
pub(crate) fn spawn_future<A: App, F>(
    handle: &tokio::runtime::Handle,
    port: &Arc<Port<A>>,
    registry: &Registry,
    id: EffectId,
    kind: EffectKind,
    name: String,
    shared: Arc<EffectShared>,
    fut: F,
) where
    F: Future<Output = ()> + Send + 'static,
{
    let started = port.clock.now();
    let inner = handle.spawn(CatchUnwind::new(fut));
    registry.insert(
        id,
        Entry {
            kind,
            name,
            started,
            shared: shared.clone(),
            abort: Some(inner.abort_handle()),
        },
    );
    let mailbox = port.mailbox.clone();
    handle.spawn(async move {
        let outcome = match inner.await {
            Ok(Ok(())) => Outcome::Done,
            Ok(Err(captured)) => Outcome::Panicked(
                crate::lock(&shared.blocking_panic)
                    .take()
                    .unwrap_or(captured),
            ),
            Err(e) if e.is_cancelled() => Outcome::Aborted,
            Err(_) => Outcome::Panicked(Captured {
                message: "effect task failed".into(),
                ..Default::default()
            }),
        };
        mailbox.push(Msg::EffectDone(id, outcome));
    });
}

/// Spawn an app effect.
pub(crate) fn spawn_app_effect<A: App>(
    handle: &tokio::runtime::Handle,
    port: &Arc<Port<A>>,
    registry: &Registry,
    services: &Arc<A::Services>,
    id: EffectId,
    kind: EffectKind,
    effect: A::Effect,
) -> String {
    let name = crate::diag::variant_name(&effect);
    let shared = Arc::new(EffectShared::new(id));
    let cx = EffectCx::<A>::new(shared.clone(), port.clone());
    let services = services.clone();
    // Build the future inside the task so a panic while constructing it is caught too.
    let fut = async move { A::run_effect(services, effect, cx).await };
    spawn_future(handle, port, registry, id, kind, name.clone(), shared, fut);
    name
}

/// After `grace`, abort the task if it is still running.
pub(crate) fn abort_after(
    handle: &tokio::runtime::Handle,
    abort: tokio::task::AbortHandle,
    grace: std::time::Duration,
) {
    handle.spawn(async move {
        tokio::time::sleep(grace).await;
        abort.abort();
    });
}
