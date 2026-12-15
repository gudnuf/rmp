//! `Cx`, the handle app code gets on the actor thread, and `EffectCx`, the handle an effect gets.

use crate::app::App;
use crate::clock::{Clock, Timestamp};
use crate::diag::{Ring, RingKind, variant_name};
use crate::effect::{EffectKind, EffectShared, Msg, Port};
use crate::id::{DeviceId, EffectId, Id, IdGen};
use crate::op::{Hlc, Op, Origin};
use std::sync::{Arc, Mutex};

pub(crate) struct PendingEffect<A: App> {
    pub id: EffectId,
    pub kind: EffectKind,
    pub effect: A::Effect,
}

pub struct Cx<A: App> {
    pub(crate) clock: Clock,
    pub(crate) ids: IdGen,
    pub(crate) hlc: Hlc,
    pub(crate) device: DeviceId,
    pub(crate) next_effect: u64,
    pub(crate) pending: Vec<PendingEffect<A>>,
    pub(crate) cancels: Vec<EffectId>,
    pub(crate) commits: Vec<Op<A::Mutation>>,
    pub(crate) ring: Arc<Mutex<Ring>>,
}

impl<A: App> Cx<A> {
    pub(crate) fn new(clock: Clock, ids: IdGen, device: DeviceId, ring: Arc<Mutex<Ring>>) -> Self {
        Cx {
            clock,
            ids,
            hlc: Hlc::default(),
            device,
            next_effect: 1,
            pending: Vec::new(),
            cancels: Vec::new(),
            commits: Vec::new(),
            ring,
        }
    }

    fn queue(&mut self, effect: A::Effect, kind: EffectKind) -> EffectId {
        let id = EffectId(self.next_effect);
        self.next_effect += 1;
        self.pending.push(PendingEffect { id, kind, effect });
        id
    }

    /// Start foreground work (expected to finish). It starts after the current handler returns.
    pub fn effect(&mut self, effect: A::Effect) -> EffectId {
        self.queue(effect, EffectKind::Foreground)
    }

    /// Start background work that lives as long as the app. Never counts toward "idle".
    pub fn daemon(&mut self, effect: A::Effect) -> EffectId {
        self.queue(effect, EffectKind::Daemon)
    }

    /// Takes effect at once: the effect's `send` returns false, its queued events are dropped, its
    /// `cancelled()` resolves, and the task is aborted if still running after `cancel_grace`.
    pub fn cancel(&mut self, id: EffectId) {
        if let Some(pos) = self.pending.iter().position(|p| p.id == id) {
            let p = self.pending.remove(pos);
            let name = variant_name(&p.effect);
            self.ring_push(RingKind::EffectCancel, format!("{id} {name} (not started)"));
            return;
        }
        self.cancels.push(id);
    }

    /// Unix millis; virtual under `TestCore`.
    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// UUIDv7 from `cx.now()`; deterministic under `TestCore`.
    pub fn new_id(&mut self) -> Id {
        let now = self.clock.now();
        Id(self.ids.next_uuid(now))
    }

    /// Goes to the diagnostics ring.
    pub fn log(&mut self, message: impl Into<String>) {
        self.ring_push(RingKind::Log, message.into());
    }

    /// Call from `on_start` with the journal's newest HLC, so a restart never issues a smaller one.
    pub fn seed_hlc(&mut self, at_least: Hlc) {
        if at_least > self.hlc {
            self.hlc = at_least;
        }
    }

    pub fn device_id(&self) -> DeviceId {
        self.device
    }

    #[doc(hidden)]
    pub fn stamp(&mut self, mutation: A::Mutation) -> Op<A::Mutation> {
        let now = self.clock.now();
        self.hlc = self.hlc.tick(now);
        Op {
            id: self.new_id(),
            hlc: self.hlc,
            device: self.device,
            origin: Origin::Local,
            mutation,
        }
    }

    #[doc(hidden)]
    pub fn committed(&mut self, op: &Op<A::Mutation>) {
        self.ring_push(RingKind::Commit, variant_name(&op.mutation));
        self.commits.push(op.clone());
    }

    pub(crate) fn ring_push(&self, kind: RingKind, summary: impl Into<String>) {
        let ts = self.clock.now();
        crate::lock(&self.ring).push(ts, kind, summary);
    }
}

pub struct EffectCx<A: App> {
    shared: Arc<EffectShared>,
    port: Arc<Port<A>>,
}

impl<A: App> Clone for EffectCx<A> {
    fn clone(&self) -> Self {
        EffectCx {
            shared: self.shared.clone(),
            port: self.port.clone(),
        }
    }
}

impl<A: App> EffectCx<A> {
    pub(crate) fn new(shared: Arc<EffectShared>, port: Arc<Port<A>>) -> Self {
        EffectCx { shared, port }
    }

    pub fn id(&self) -> EffectId {
        self.shared.id
    }

    /// Deliver an event to `on_event`. False once cancelled, or when the core is closed or faulted.
    pub fn send(&self, event: A::Event) -> bool {
        if self.shared.is_cancelled() || self.port.is_stopped() {
            return false;
        }
        self.port
            .mailbox
            .push(Msg::Event(Some(self.shared.clone()), event));
        true
    }

    pub fn is_cancelled(&self) -> bool {
        self.shared.is_cancelled() || self.port.is_stopped()
    }

    /// Resolves when the effect is cancelled.
    pub async fn cancelled(&self) {
        self.shared.cancelled().await
    }

    pub fn now(&self) -> Timestamp {
        self.port.clock.now()
    }

    /// Sleep for `d` (virtual time under `TestCore`). Returns false, early, if the effect is cancelled.
    pub async fn sleep(&self, d: std::time::Duration) -> bool {
        tokio::select! {
            _ = tokio::time::sleep(d) => !self.is_cancelled(),
            _ = self.shared.cancelled() => false,
        }
    }

    /// Run blocking or CPU-heavy work on tokio's blocking pool. A panic in `f` is a panic of this effect.
    pub async fn blocking<R: Send + 'static>(&self, f: impl FnOnce() -> R + Send + 'static) -> R {
        let shared = self.shared.clone();
        match tokio::task::spawn_blocking(move || crate::panic::guarded(f)).await {
            Ok(Ok(r)) => r,
            Ok(Err(captured)) => {
                let message = captured.message.clone();
                *crate::lock(&shared.blocking_panic) = Some(captured);
                std::panic::resume_unwind(Box::new(message))
            }
            Err(e) => std::panic::resume_unwind(Box::new(format!("blocking task failed: {e}"))),
        }
    }
}
