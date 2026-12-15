//! `TestCore`: drive an `App` on the test thread, with a tokio current-thread runtime whose clock is
//! paused. Effects are values: they are recorded, never run implicitly, and `run_effects` really runs them.
//! The emit throttle is modelled on virtual time, so coalescing is testable.

use crate::app::{App, Boot, Recovery};
use crate::clock::{Clock, VIRTUAL_EPOCH_MS};
use crate::core_impl::{Options, prepare};
use crate::cx::Cx;
use crate::diag::{Ring, RingKind, variant_name};
use crate::effect::{self, EffectKind, Msg, Outcome, Port, Registry};
use crate::id::{EffectId, IdGen};
use crate::launch;
use crate::op::{Op, Origin};
use crate::secret::MemorySecretStore;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const EFFECT_LIMIT: Duration = Duration::from_secs(60);

pub struct TestCore<A: App> {
    // Field order matters for Drop: the app goes before the runtime, the runtime before the temp dir.
    app: Option<A>,
    services: Option<Arc<A::Services>>,
    cx: Cx<A>,
    port: Arc<Port<A>>,
    registry: Arc<Registry>,
    pending: Vec<A::Effect>,
    pending_meta: Vec<(EffectId, EffectKind)>,
    rev: u64,
    last_state: Option<A::State>,
    last_emit_ms: Option<u64>,
    committed: Vec<Op<A::Mutation>>,
    args: Vec<String>,
    data_dir: PathBuf,
    cache_dir: PathBuf,
    options: Options,
    rt: tokio::runtime::Runtime,
    root: PathBuf,
}

impl<A: App> Default for TestCore<A> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: App> TestCore<A> {
    /// Temp dirs, a virtual clock at 2026-01-01T00:00:00Z, seeded ids.
    pub fn new() -> Self {
        Self::with_args(&[])
    }

    pub fn with_args(args: &[&str]) -> Self {
        Self::build(args.iter().map(|s| s.to_string()).collect(), 0x5EED_0001)
    }

    fn build(args: Vec<String>, seed: u64) -> Self {
        crate::panic::install_hook();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("tokio runtime");
        let clock = {
            let _g = rt.enter();
            Clock::virtual_at(VIRTUAL_EPOCH_MS)
        };
        let root = std::env::temp_dir().join(format!("rmp-testcore-{}", uuid::Uuid::new_v4()));
        let data_dir = root.join("data");
        let cache_dir = root.join("cache");
        let ring = Arc::new(Mutex::new(Ring::new(Options::default().ring_capacity)));
        let mut ids = IdGen::seeded(seed);
        let (_, rt_args) = launch::parse(&args);
        let prepared =
            prepare(&data_dir, &cache_dir, &rt_args, &mut ids, clock.now()).expect("temp dirs");
        let cx = Cx::new(clock.clone(), ids, prepared.device_id, ring);
        let mut t = TestCore {
            app: None,
            services: None,
            cx,
            port: Arc::new(Port::new(clock)),
            registry: Arc::new(Registry::default()),
            pending: Vec::new(),
            pending_meta: Vec::new(),
            rev: 0,
            last_state: None,
            last_emit_ms: None,
            committed: Vec::new(),
            args,
            data_dir,
            cache_dir,
            options: Options::default(),
            rt,
            root,
        };
        t.boot();
        t
    }

    /// init + on_start on the current dirs (first start and every restart).
    fn boot(&mut self) {
        // Like `Core::start`: `rmp-dispatch=<json>` launch args run after `on_start`.
        for raw in self.boot_inner() {
            match serde_json::from_str::<A::Action>(&raw) {
                Ok(a) => {
                    self.dispatch(a);
                }
                Err(e) => self
                    .cx
                    .ring_push(RingKind::Warn, format!("rmp-dispatch skipped: {e}")),
            }
        }
    }

    fn boot_inner(&mut self) -> Vec<String> {
        let _g = self.rt.enter();
        let (app_args, rt_args) = launch::parse(&self.args);
        let mut ids = self.cx.ids.clone();
        let prepared = prepare(
            &self.data_dir,
            &self.cache_dir,
            &rt_args,
            &mut ids,
            self.cx.now(),
        )
        .expect("dirs");
        self.cx.ids = ids;
        let boot = Boot {
            data_dir: prepared.data_dir,
            cache_dir: prepared.cache_dir,
            args: app_args,
            ephemeral: rt_args.ephemeral,
            device_id: prepared.device_id,
            secrets: Arc::new(MemorySecretStore::new()),
            clock: self.cx.clock.clone(),
        };
        if prepared.device_is_new {
            let _ = prepared.sidecar.write_json(
                "device.json",
                &serde_json::json!({"device_id": prepared.device_id.to_string()}),
            );
        }
        self.cx.device = prepared.device_id;
        let (app, services) = A::init(&boot).unwrap_or_else(|e| panic!("App::init failed: {e}"));
        self.app = Some(app);
        self.services = Some(Arc::new(services));
        self.rev = 0;
        self.last_state = Some(self.app().view());
        self.last_emit_ms = Some(self.cx.now());
        self.app.as_mut().unwrap().on_start(&mut self.cx);
        self.after_handler();
        self.flush();
        rt_args.dispatch
    }

    fn app_mut(&mut self) -> &mut A {
        self.app.as_mut().expect("app")
    }

    pub fn app(&self) -> &A {
        self.app.as_ref().expect("app")
    }

    pub fn dispatch(&mut self, action: A::Action) -> &mut Self {
        {
            let _g = self.rt.enter();
            self.cx.ring_push(RingKind::Action, variant_name(&action));
            let TestCore { app, cx, .. } = self;
            app.as_mut().expect("app").on_action(action, cx);
        }
        self.after_handler();
        self.flush();
        self
    }

    /// Feed an event by hand (`from = None`).
    pub fn event(&mut self, event: A::Event) -> &mut Self {
        {
            let _g = self.rt.enter();
            let TestCore { app, cx, .. } = self;
            app.as_mut().expect("app").on_event(event, None, cx);
        }
        self.after_handler();
        self.flush();
        self
    }

    /// Issued and not yet taken; never run implicitly.
    pub fn effects(&self) -> &[A::Effect] {
        &self.pending
    }

    pub fn take_effects(&mut self) -> Vec<A::Effect> {
        self.pending_meta.clear();
        std::mem::take(&mut self.pending)
    }

    /// Really run pending effects until no foreground effect remains. Timers fire instantly (paused clock,
    /// auto-advance). Daemons run alongside and are left running.
    pub fn run_effects(&mut self) -> &mut Self {
        self.spawn_pending();
        let started = {
            let _g = self.rt.enter();
            tokio::time::Instant::now()
        };
        let mailbox = self.port.mailbox.clone();
        loop {
            if self.registry.foreground_active() == 0 && mailbox.depth() == 0 {
                break;
            }
            let deadline = started + EFFECT_LIMIT;
            let mb = mailbox.clone();
            let msg = self.rt.block_on(async move {
                tokio::select! {
                    m = mb.pop_async() => Some(m),
                    _ = tokio::time::sleep_until(deadline) => None,
                }
            });
            let Some(first) = msg else {
                let running: Vec<String> = self
                    .registry
                    .summaries(self.cx.now())
                    .into_iter()
                    .filter(|e| e.kind == EffectKind::Foreground && !e.cancelled)
                    .map(|e| e.name)
                    .collect();
                panic!(
                    "effect never finished within 60 s of virtual time: {running:?}; if it is meant to live forever, start it with cx.daemon"
                );
            };
            self.handle(first);
            for _ in 0..self.options.drain_max {
                let Some(m) = mailbox.try_pop() else { break };
                self.handle(m);
            }
            self.spawn_pending();
            self.maybe_emit();
        }
        self.flush();
        self
    }

    /// Move `cx.now()` and tokio time together, then handle whatever the timers produced.
    pub fn advance(&mut self, by: Duration) -> &mut Self {
        self.rt.block_on(tokio::time::advance(by));
        self.rt.block_on(tokio::task::yield_now());
        while let Some(m) = self.port.mailbox.try_pop() {
            self.handle(m);
        }
        self.spawn_pending();
        self.flush();
        self
    }

    pub fn state(&self) -> A::State {
        let _g = self.rt.enter();
        self.app().view()
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// Every op committed so far, in order (across restarts).
    pub fn committed(&self) -> &[Op<A::Mutation>] {
        &self.committed
    }

    /// Drop the app, then run init + on_start again on the same dirs.
    pub fn restart(&mut self) -> &mut Self {
        self.registry.abort_all();
        self.registry.clear();
        self.port
            .stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.rt.block_on(tokio::task::yield_now());
        self.app = None;
        self.services = None;
        self.pending.clear();
        self.pending_meta.clear();
        self.port = Arc::new(Port::new(self.cx.clock.clone()));
        self.cx.hlc = Default::default();
        self.cx.pending.clear();
        self.cx.cancels.clear();
        self.boot();
        self
    }

    /// Restart this app; build a second app in a fresh dir, `apply` every committed op to it with
    /// `Origin::Replay`, restart it too, and assert both views are equal. Proves the journal is complete.
    pub fn assert_replay_equivalent(&mut self) {
        self.restart();
        let mut other = Self::build(self.args.clone(), 0x5EED_0002);
        // Each op is applied twice: `apply` must be idempotent (the same op twice is a no-op, M1-SPEC 3.3).
        for op in &self.committed {
            let mut op = op.clone();
            op.origin = Origin::Replay;
            let _g = other.rt.enter();
            for _ in 0..2 {
                other
                    .app_mut()
                    .apply(&op)
                    .unwrap_or_else(|e| panic!("replaying {:?} failed: {e}", op.id));
            }
        }
        other.restart();
        let a = self.state();
        let b = other.state();
        assert!(
            a == b,
            "replaying the journal (each op twice) into a fresh store gives a different view\n  original: {}\n  replayed: {}",
            serde_json::to_string(&a).unwrap_or_default(),
            serde_json::to_string(&b).unwrap_or_default()
        );
    }

    /// Assert the state's JSON form is at most `max_json_bytes`, and that no top-level field is over the
    /// 32 KiB per-field budget of 3.2 rule 3.
    pub fn assert_state_budget(&self, max_json_bytes: usize) {
        let v = serde_json::to_value(self.state()).expect("state serializes");
        let total = serde_json::to_vec(&v).map(|b| b.len()).unwrap_or(0);
        assert!(
            total <= max_json_bytes,
            "state is {total} JSON bytes, budget {max_json_bytes}"
        );
        if let serde_json::Value::Object(m) = v {
            for (k, f) in m {
                let n = serde_json::to_vec(&f).map(|b| b.len()).unwrap_or(0);
                assert!(
                    n <= 32 * 1024,
                    "field `{k}` is {n} JSON bytes; window it in Rust (M1-SPEC 3.2 rule 3)"
                );
            }
        }
    }

    fn after_handler(&mut self) {
        self.committed.append(&mut self.cx.commits);
        for p in std::mem::take(&mut self.cx.pending) {
            self.pending_meta.push((p.id, p.kind));
            self.pending.push(p.effect);
        }
        for id in std::mem::take(&mut self.cx.cancels) {
            if let Some(pos) = self.pending_meta.iter().position(|(pid, _)| *pid == id) {
                self.pending_meta.remove(pos);
                self.pending.remove(pos);
            } else if let Some((Some(abort), _)) = self.registry.cancel(id) {
                effect::abort_after(self.rt.handle(), abort, self.options.cancel_grace);
            }
        }
    }

    fn spawn_pending(&mut self) {
        let _g = self.rt.enter();
        let services = self.services.clone().expect("services");
        let effects = std::mem::take(&mut self.pending);
        let meta = std::mem::take(&mut self.pending_meta);
        for (e, (id, kind)) in effects.into_iter().zip(meta) {
            effect::spawn_app_effect::<A>(
                self.rt.handle(),
                &self.port,
                &self.registry,
                &services,
                id,
                kind,
                e,
            );
        }
    }

    fn handle(&mut self, msg: Msg<A>) {
        let _g = self.rt.enter();
        match msg {
            Msg::Action(a) => {
                let TestCore { app, cx, .. } = self;
                app.as_mut().expect("app").on_action(a, cx);
            }
            Msg::Event(sender, e) => {
                if sender.as_ref().is_some_and(|s| s.is_cancelled()) {
                    return;
                }
                let from = sender.map(|s| s.id);
                let TestCore { app, cx, .. } = self;
                app.as_mut().expect("app").on_event(e, from, cx);
            }
            Msg::EffectDone(id, outcome) => {
                let entry = self.registry.remove(id);
                if let Outcome::Panicked(c) = outcome {
                    let name = entry.map(|e| e.name).unwrap_or_default();
                    let info = c.clone().into_fault(
                        crate::panic::FaultOrigin::Effect,
                        self.rev,
                        self.cx.new_id().to_string(),
                        self.cx.now(),
                    );
                    let TestCore { app, cx, .. } = self;
                    let r = app.as_mut().expect("app").on_effect_panic(&info, id, cx);
                    if r == Recovery::Fault {
                        panic!(
                            "effect {name} ({id}) panicked: {} at {}",
                            c.message, c.location
                        );
                    }
                }
            }
            Msg::Fault(f) => panic!("fault: {}", f.message),
            // TestCore has no listener; subscriptions only exist on Core.
            Msg::Subscribe(_) | Msg::Shutdown => {}
        }
        self.after_handler();
    }

    /// Emit if the state changed and the emit interval has passed on the virtual clock.
    fn maybe_emit(&mut self) {
        // Read the clock inside the runtime: outside it, tokio's Instant falls back to the real clock.
        let now = {
            let _g = self.rt.enter();
            self.cx.now()
        };
        if let Some(l) = self.last_emit_ms
            && now < l + self.options.emit_interval.as_millis() as u64
        {
            return;
        }
        self.flush();
    }

    /// Emit now if the state changed.
    fn flush(&mut self) {
        let state = {
            let _g = self.rt.enter();
            self.app().view()
        };
        if self.last_state.as_ref() != Some(&state) {
            self.rev += 1;
            self.last_state = Some(state);
            let _g = self.rt.enter();
            self.last_emit_ms = Some(self.cx.now());
        }
    }
}

impl<A: App> Drop for TestCore<A> {
    fn drop(&mut self) {
        self.registry.abort_all();
        self.app = None;
        self.services = None;
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
