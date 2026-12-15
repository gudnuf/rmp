//! `Core`: one actor thread owning the app, a tokio pool for effects, snapshots with a revision number.

use crate::app::{App, Boot, Recovery};
use crate::clock::{Clock, Timestamp, rfc3339, system_now_ms};
use crate::cx::Cx;
use crate::diag::{Ring, RingKind, variant_name};
use crate::effect::{self, EffectKind, EffectShared, EffectSummary, Msg, Outcome, Port, Registry};
use crate::id::{DeviceId, EffectId, IdGen};
use crate::launch::{self, PanicPoint, RuntimeArgs};
use crate::panic::{self, Captured, Fault, FaultOrigin, guarded};
use crate::secret::{MemorySecretStore, SecretStore};
use crate::sidecar::Sidecar;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const RUNTIME_VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct CoreConfig {
    pub data_dir: String,
    pub cache_dir: String,
    pub launch_args: Vec<String>,
}

pub struct Host {
    pub secrets: Arc<dyn SecretStore>,
}

impl Default for Host {
    fn default() -> Self {
        Host {
            secrets: Arc::new(MemorySecretStore::new()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub emit_interval: Duration,
    pub drain_max: usize,
    pub effect_threads: usize,
    pub ring_capacity: usize,
    pub cancel_grace: Duration,
    pub launch_settle: Duration,
    pub shutdown_timeout: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            emit_interval: Duration::from_millis(16),
            drain_max: 64,
            effect_threads: 2,
            ring_capacity: 256,
            cancel_grace: Duration::from_millis(250),
            launch_settle: Duration::from_secs(5),
            shutdown_timeout: Duration::from_secs(2),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Snapshot<S> {
    pub rev: u64,
    pub state: S,
}

pub trait Listener<S>: Send + Sync + 'static {
    fn on_state(&self, rev: u64, state: S);
    fn on_fault(&self, fault: Fault);
}

#[derive(Clone, Debug, Serialize)]
pub struct CoreInfo {
    pub runtime_version: String,
    pub ephemeral: bool,
    pub device_id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("init failed: {0}")]
    Init(String),
    #[error("core faulted: {}", .0.message)]
    Faulted(Fault),
    #[error("core closed")]
    Closed,
}

/// Directories and identity worked out before `init` (shared with `TestCore`).
pub(crate) struct Prepared {
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub sidecar: Sidecar,
    pub device_id: DeviceId,
    pub device_is_new: bool,
}

pub(crate) fn prepare(
    data_dir: &Path,
    cache_dir: &Path,
    rt: &RuntimeArgs,
    ids: &mut IdGen,
    now: Timestamp,
) -> std::io::Result<Prepared> {
    std::fs::create_dir_all(data_dir)?;
    std::fs::create_dir_all(cache_dir)?;
    let sidecar = Sidecar::new(data_dir);
    std::fs::create_dir_all(sidecar.dir())?;
    let existing = sidecar
        .read_json("device.json")
        .and_then(|v| {
            v.get("device_id")
                .and_then(|d| d.as_str())
                .map(str::to_owned)
        })
        .and_then(|s| uuid::Uuid::parse_str(&s).ok());
    let (device_id, device_is_new) = match existing {
        Some(u) => (DeviceId(u), false),
        None => (DeviceId(ids.next_uuid(now)), true),
    };
    let effective = if rt.ephemeral {
        let root = cache_dir.join("rmp-ephemeral");
        // Earlier ephemeral launches left their throwaway dirs behind: remove the stale ones (best effort;
        // anything touched in the last hour may belong to a core that is still running).
        if let Ok(rd) = std::fs::read_dir(&root) {
            for e in rd.flatten() {
                let stale = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age > std::time::Duration::from_secs(3600));
                if stale {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        let d = root.join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir_all(&d)?;
        d
    } else {
        data_dir.to_path_buf()
    };
    Ok(Prepared {
        data_dir: effective,
        cache_dir: cache_dir.to_path_buf(),
        sidecar,
        device_id,
        device_is_new,
    })
}

pub(crate) fn debug_panic(point: PanicPoint) -> ! {
    panic!("rmp debug panic ({})", point.name())
}

struct IdleState {
    idle: bool,
    /// Messages the actor had taken from the mailbox when it last declared itself idle.
    seen: u64,
}

thread_local! {
    /// True while this thread is inside a listener callback.
    static IN_LISTENER: Cell<bool> = const { Cell::new(false) };
}

/// Call a listener as a catch site, marking the thread as inside a listener callback.
fn deliver(f: impl FnOnce()) -> Result<(), Captured> {
    let was = IN_LISTENER.with(|c| c.replace(true));
    let r = guarded(f);
    IN_LISTENER.with(|c| c.set(was));
    r
}

/// Install `listener` and give it the current snapshot (and the fault, if any) under the listener slot, so
/// no emit can reach it before its first snapshot.
fn subscribe_now<A: App>(shared: &Shared<A>, listener: Arc<dyn Listener<A::State>>) {
    let mut slot = crate::lock(&shared.listener);
    let snap = crate::lock(&shared.snapshot).clone();
    let fault = crate::lock(&shared.fault).clone();
    let l = listener.clone();
    let ok = deliver(move || {
        if let Some(snap) = snap {
            l.on_state(snap.rev, snap.state);
        }
        if let Some(f) = fault {
            l.on_fault(f);
        }
    });
    match ok {
        Ok(()) => *slot = Some(listener),
        Err(c) => {
            *slot = None;
            drop(slot);
            crate::lock(&shared.ring).push(
                shared.clock.now(),
                RingKind::Warn,
                format!(
                    "listener panicked and was dropped: {} at {}",
                    c.message, c.location
                ),
            );
        }
    }
}

struct Shared<A: App> {
    port: Arc<Port<A>>,
    snapshot: Mutex<Option<Snapshot<A::State>>>,
    /// Held while the listener is called, so `subscribe` can never miss or reorder an emit.
    listener: Mutex<Option<Arc<dyn Listener<A::State>>>>,
    fault: Mutex<Option<Fault>>,
    faulted: AtomicBool,
    closed: AtomicBool,
    idle: Mutex<IdleState>,
    idle_cv: Condvar,
    registry: Arc<Registry>,
    ring: Arc<Mutex<Ring>>,
    info: CoreInfo,
    state_json_bytes: AtomicU64,
    budget_warnings: Mutex<Vec<String>>,
    commit_log: Mutex<Vec<String>>,
    sidecar: Sidecar,
    clock: Clock,
    mailbox_warned: AtomicBool,
}

impl<A: App> Shared<A> {
    fn push(&self, msg: Msg<A>) {
        self.port.mailbox.push(msg);
    }

    fn set_idle(&self, idle: bool, seen: u64) {
        let mut g = crate::lock(&self.idle);
        g.idle = idle;
        g.seen = seen;
        drop(g);
        self.idle_cv.notify_all();
    }

    fn diagnostics(&self) -> Value {
        let now = self.clock.now();
        let rev = crate::lock(&self.snapshot)
            .as_ref()
            .map(|s| s.rev)
            .unwrap_or(0);
        let effects: Vec<Value> = self
            .registry
            .summaries(now)
            .into_iter()
            .map(|e| json!({"id": e.id, "kind": e.kind, "name": e.name, "age_ms": e.age_ms, "cancelled": e.cancelled}))
            .collect();
        json!({
            "info": self.info,
            "rev": rev,
            "fault": *crate::lock(&self.fault),
            "effects": effects,
            "mailbox_depth": self.port.mailbox.depth(),
            "state_json_bytes": self.state_json_bytes.load(Ordering::SeqCst),
            "warnings": *crate::lock(&self.budget_warnings),
            "ring": crate::lock(&self.ring).entries(),
        })
    }
}

pub struct Core<A: App> {
    shared: Arc<Shared<A>>,
    services: Arc<A::Services>,
    actor: Mutex<Option<(std::thread::JoinHandle<()>, std::sync::mpsc::Receiver<()>)>>,
    rt: Mutex<Option<tokio::runtime::Runtime>>,
    options: Options,
}

impl<A: App> Core<A> {
    pub fn start(config: CoreConfig, host: Host) -> Result<Self, CoreError> {
        Self::start_with(config, host, Options::default())
    }

    pub fn start_with(config: CoreConfig, host: Host, options: Options) -> Result<Self, CoreError> {
        panic::install_hook();
        let t0 = Instant::now();
        let started_at = system_now_ms();
        let clock = Clock::system();
        let (args, rt_args) = launch::parse(&config.launch_args);
        let mut ids = IdGen::random();
        let prepared = prepare(
            Path::new(&config.data_dir),
            Path::new(&config.cache_dir),
            &rt_args,
            &mut ids,
            clock.now(),
        )
        .map_err(|e| CoreError::Init(format!("data dir {}: {e}", config.data_dir)))?;
        panic::register_sidecar(prepared.sidecar.dir().to_path_buf());

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(options.effect_threads.max(1))
            .thread_name("rmp-effect")
            .enable_time()
            .build()
            .map_err(|e| CoreError::Init(format!("tokio runtime: {e}")))?;

        let ring = Arc::new(Mutex::new(Ring::new(options.ring_capacity)));
        for note in &rt_args.notes {
            crate::lock(&ring).push(clock.now(), RingKind::Warn, note.clone());
        }
        let shared = Arc::new(Shared::<A> {
            port: Arc::new(Port::new(clock.clone())),
            snapshot: Mutex::new(None),
            listener: Mutex::new(None),
            fault: Mutex::new(None),
            faulted: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            idle: Mutex::new(IdleState {
                idle: false,
                seen: 0,
            }),
            idle_cv: Condvar::new(),
            registry: Arc::new(Registry::default()),
            ring,
            info: CoreInfo {
                runtime_version: RUNTIME_VERSION.to_owned(),
                ephemeral: rt_args.ephemeral,
                device_id: prepared.device_id.to_string(),
            },
            state_json_bytes: AtomicU64::new(0),
            budget_warnings: Mutex::new(Vec::new()),
            commit_log: Mutex::new(Vec::new()),
            sidecar: prepared.sidecar.clone(),
            clock: clock.clone(),
            mailbox_warned: AtomicBool::new(false),
        });

        let boot = Boot {
            data_dir: prepared.data_dir.clone(),
            cache_dir: prepared.cache_dir.clone(),
            args,
            ephemeral: rt_args.ephemeral,
            device_id: prepared.device_id,
            secrets: host.secrets.clone(),
            clock: clock.clone(),
        };
        let (init_tx, init_rx) =
            std::sync::mpsc::sync_channel::<Result<Arc<A::Services>, CoreError>>(1);
        let (exit_tx, exit_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let start = StartInfo {
            t0,
            started_at,
            rt_args,
            device_is_new: prepared.device_is_new,
            ids,
        };
        let thread_shared = shared.clone();
        let handle = runtime.handle().clone();
        let thread_options = options.clone();
        let thread = std::thread::Builder::new()
            .name("rmp-actor".into())
            .spawn(move || {
                actor_main::<A>(
                    thread_shared.clone(),
                    handle,
                    thread_options,
                    boot,
                    start,
                    init_tx,
                );
                thread_shared.closed.store(true, Ordering::SeqCst);
                thread_shared.port.stopped.store(true, Ordering::SeqCst);
                thread_shared.registry.abort_all();
                thread_shared.set_idle(true, u64::MAX);
                let _ = exit_tx.send(());
            })
            .map_err(|e| CoreError::Init(format!("actor thread: {e}")))?;

        match init_rx.recv() {
            Ok(Ok(services)) => Ok(Core {
                shared,
                services,
                actor: Mutex::new(Some((thread, exit_rx))),
                rt: Mutex::new(Some(runtime)),
                options,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                runtime.shutdown_timeout(options.shutdown_timeout);
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                runtime.shutdown_timeout(options.shutdown_timeout);
                Err(CoreError::Init("actor thread exited during init".into()))
            }
        }
    }

    /// Never waits on the actor.
    pub fn snapshot(&self) -> Snapshot<A::State> {
        crate::lock(&self.shared.snapshot)
            .clone()
            .expect("snapshot is set before the constructor returns")
    }

    /// Enqueue only; never blocks.
    pub fn dispatch(&self, action: A::Action) -> Result<(), CoreError> {
        self.check_open()?;
        self.shared.push(Msg::Action(action));
        let depth = self.shared.port.mailbox.depth();
        if depth > 10_000 && !self.shared.mailbox_warned.swap(true, Ordering::SeqCst) {
            crate::lock(&self.shared.ring).push(
                self.shared.clock.now(),
                RingKind::Warn,
                format!("mailbox depth {depth} passed 10000"),
            );
        } else if depth < 5_000 {
            self.shared.mailbox_warned.store(false, Ordering::SeqCst);
        }
        Ok(())
    }

    /// One listener; replaces the previous. The current snapshot is delivered at once, followed by the
    /// current fault if there is one, in order with later emits.
    pub fn subscribe(&self, listener: Arc<dyn Listener<A::State>>) {
        if IN_LISTENER.with(Cell::get) {
            // Called from inside a listener callback, which holds the listener slot: hand it to the actor.
            self.shared.push(Msg::Subscribe(listener));
            return;
        }
        subscribe_now(&self.shared, listener);
    }

    /// High-rate bytes, handed to `App::ingest` on this thread.
    pub fn ingest(&self, stream: u32, bytes: &[u8]) -> Result<(), CoreError> {
        self.check_open()?;
        let services = &self.services;
        match guarded(|| A::ingest(services, stream, bytes)) {
            Ok(()) => Ok(()),
            Err(c) => {
                let rev = self.snapshot().rev;
                let fault = c.into_fault(
                    FaultOrigin::Ingest,
                    rev,
                    uuid::Uuid::now_v7().to_string(),
                    system_now_ms(),
                );
                // Publish the fault and stop the port here, so later calls fail at once with this fault.
                // `faulted` is set by the actor once it has written the sidecar and told the listener
                // (setting it here could make the actor exit before it handles `Msg::Fault`).
                {
                    let mut slot = crate::lock(&self.shared.fault);
                    if slot.is_none() {
                        *slot = Some(fault.clone());
                    }
                }
                self.shared.port.stopped.store(true, Ordering::SeqCst);
                self.shared.push(Msg::Fault(fault.clone()));
                Err(CoreError::Faulted(fault))
            }
        }
    }

    pub fn info(&self) -> CoreInfo {
        self.shared.info.clone()
    }

    pub fn diagnostics_json(&self) -> String {
        self.shared.diagnostics().to_string()
    }

    pub fn fault(&self) -> Option<Fault> {
        crate::lock(&self.shared.fault).clone()
    }

    /// True when the mailbox is empty, no foreground effect is running and the latest state has been
    /// emitted (or the core has stopped). False if `timeout` passes first.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut g = crate::lock(&self.shared.idle);
        loop {
            if self.shared.closed.load(Ordering::SeqCst)
                || self.shared.faulted.load(Ordering::SeqCst)
            {
                return true;
            }
            if g.idle && g.seen >= self.shared.port.mailbox.pushed() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            g = self
                .shared
                .idle_cv
                .wait_timeout(g, deadline - now)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }

    /// Stop accepting messages, cancel effects, join the actor and stop tokio, bounded by
    /// `Options.shutdown_timeout`. Also runs on `Drop`.
    pub fn shutdown(&self) {
        let Some((thread, exited)) = crate::lock(&self.actor).take() else {
            return;
        };
        let deadline = Instant::now() + self.options.shutdown_timeout;
        self.shared.closed.store(true, Ordering::SeqCst);
        self.shared.port.stopped.store(true, Ordering::SeqCst);
        self.shared.registry.abort_all();
        self.shared.push(Msg::Shutdown);
        if exited.recv_timeout(self.options.shutdown_timeout).is_ok() {
            let _ = thread.join();
        }
        if let Some(rt) = crate::lock(&self.rt).take() {
            rt.shutdown_timeout(deadline.saturating_duration_since(Instant::now()));
        }
    }

    #[doc(hidden)]
    /// Variant names of the mutations committed since the last call (used by `drive`).
    pub fn take_commit_log(&self) -> Vec<String> {
        std::mem::take(&mut *crate::lock(&self.shared.commit_log))
    }

    #[doc(hidden)]
    pub fn effects(&self) -> Vec<EffectSummary> {
        self.shared.registry.summaries(self.shared.clock.now())
    }

    #[doc(hidden)]
    pub fn sidecar_dir(&self) -> PathBuf {
        self.shared.sidecar.dir().to_path_buf()
    }

    fn check_open(&self) -> Result<(), CoreError> {
        if let Some(f) = self.fault() {
            return Err(CoreError::Faulted(f));
        }
        if self.shared.faulted.load(Ordering::SeqCst) {
            let f = self.fault().unwrap_or_else(|| Fault {
                id: String::new(),
                message: "core faulted".into(),
                location: String::new(),
                thread: String::new(),
                origin: FaultOrigin::Action,
                rev: 0,
                backtrace: String::new(),
                ts: 0,
            });
            return Err(CoreError::Faulted(f));
        }
        if self.shared.closed.load(Ordering::SeqCst) {
            return Err(CoreError::Closed);
        }
        Ok(())
    }
}

impl<A: App> Drop for Core<A> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct StartInfo {
    t0: Instant,
    started_at: Timestamp,
    rt_args: RuntimeArgs,
    device_is_new: bool,
    ids: IdGen,
}

enum Settle {
    Pending { deadline: Instant },
    Done,
}

struct BudgetTracker {
    big_emits: BTreeMap<String, VecDeque<Instant>>,
    warned: std::collections::BTreeSet<String>,
}

const FIELD_BUDGET: usize = 32 * 1024;
const PATCH_BUDGET: usize = 256 * 1024;

struct Actor<A: App> {
    app: A,
    cx: Cx<A>,
    shared: Arc<Shared<A>>,
    services: Arc<A::Services>,
    handle: tokio::runtime::Handle,
    options: Options,
    rev: u64,
    seen: u64,
    last_emit: Option<Instant>,
    needs_view: bool,
    /// The kind of handler that ran last; a `view()` panic is attributed to it.
    last_origin: FaultOrigin,
    measure: bool,
    prev_fields: Option<Map<String, Value>>,
    field_sizes: BTreeMap<String, usize>,
    dump: bool,
    last_dump: Option<Instant>,
    dump_pending: bool,
    settle: Settle,
    ready: Map<String, Value>,
    panic_on_action: bool,
    budget: BudgetTracker,
    stop: bool,
}

fn actor_main<A: App>(
    shared: Arc<Shared<A>>,
    handle: tokio::runtime::Handle,
    options: Options,
    boot: Boot,
    start: StartInfo,
    init_tx: std::sync::mpsc::SyncSender<Result<Arc<A::Services>, CoreError>>,
) {
    let rt_args = start.rt_args;
    let sidecar = shared.sidecar.clone();
    let now = || shared.clock.now();

    // init
    let panic_point = rt_args.panic;
    let init = guarded(|| {
        if panic_point == Some(PanicPoint::Init) {
            debug_panic(PanicPoint::Init);
        }
        A::init(&boot)
    });
    let (app, services) = match init {
        Err(c) => {
            let fault = c.into_fault(
                FaultOrigin::Init,
                0,
                uuid::Uuid::now_v7().to_string(),
                now(),
            );
            write_panic(&sidecar, &fault);
            let _ = init_tx.send(Err(CoreError::Init(fault.message)));
            return;
        }
        Ok(Err(e)) => {
            let _ = init_tx.send(Err(CoreError::Init(e.0)));
            return;
        }
        Ok(Ok(v)) => v,
    };
    if start.device_is_new {
        let _ = sidecar.write_json(
            "device.json",
            &json!({"device_id": boot.device_id.to_string()}),
        );
    }
    let services = Arc::new(services);
    let cx = Cx::<A>::new(
        shared.clock.clone(),
        start.ids,
        boot.device_id,
        shared.ring.clone(),
    );
    let state0 = match guarded(|| app.view()) {
        Ok(s) => s,
        Err(c) => {
            let fault = c.into_fault(
                FaultOrigin::Init,
                0,
                uuid::Uuid::now_v7().to_string(),
                now(),
            );
            write_panic(&sidecar, &fault);
            let _ = init_tx.send(Err(CoreError::Init(fault.message)));
            return;
        }
    };
    *crate::lock(&shared.snapshot) = Some(Snapshot {
        rev: 0,
        state: state0,
    });

    let measure = cfg!(debug_assertions) || rt_args.dump_state;
    let mut actor = Actor {
        app,
        cx,
        shared: shared.clone(),
        services: services.clone(),
        handle,
        options: options.clone(),
        rev: 0,
        seen: 0,
        last_emit: None,
        needs_view: true,
        last_origin: FaultOrigin::Start,
        measure,
        prev_fields: None,
        field_sizes: BTreeMap::new(),
        dump: rt_args.dump_state,
        last_dump: None,
        dump_pending: rt_args.dump_state,
        settle: Settle::Done,
        ready: Map::new(),
        panic_on_action: panic_point == Some(PanicPoint::Action),
        budget: BudgetTracker {
            big_emits: BTreeMap::new(),
            warned: Default::default(),
        },
        stop: false,
    };
    if measure {
        let s = crate::lock(&shared.snapshot)
            .as_ref()
            .map(|s| s.state.clone());
        if let Some(s) = s {
            actor.measure_state(&s);
        }
    }

    // on_start
    let start_result = {
        let Actor { app, cx, .. } = &mut actor;
        guarded(|| {
            if panic_point == Some(PanicPoint::Start) {
                debug_panic(PanicPoint::Start);
            }
            app.on_start(cx)
        })
    };
    actor.after_handler();
    if let Err(c) = start_result {
        actor.fault(c, FaultOrigin::Start);
    } else {
        actor.start_effects();
        if panic_point == Some(PanicPoint::Effect) {
            actor.spawn_debug_panic_effect();
        }
        for raw in &rt_args.dispatch {
            match serde_json::from_str::<A::Action>(raw) {
                Ok(a) => shared.push(Msg::Action(a)),
                Err(e) => actor
                    .cx
                    .ring_push(RingKind::Warn, format!("rmp-dispatch skipped: {e}")),
            }
        }
    }

    // ready.json
    let init_ms = start.t0.elapsed().as_millis() as u64;
    if init_ms > 250 {
        actor.cx.ring_push(
            RingKind::Warn,
            format!("W_INIT_SLOW init and on_start took {init_ms} ms"),
        );
    }
    let fault_id = crate::lock(&shared.fault).as_ref().map(|f| f.id.clone());
    actor.ready = json!({
        "pid": std::process::id(),
        "rev": 0,
        "runtime": RUNTIME_VERSION,
        "launch_id": rt_args.launch_id,
        "started_at": rfc3339(start.started_at),
        "init_ms": init_ms,
        "ephemeral": rt_args.ephemeral,
        "device_id": boot.device_id.to_string(),
        "data_dir": boot.data_dir.display().to_string(),
        "fault": fault_id,
        "settled": false,
    })
    .as_object()
    .cloned()
    .unwrap_or_default();
    if fault_id.is_some() {
        actor.ready.insert("settled".into(), json!(true));
    }
    actor.write_ready();
    if actor.dump {
        actor.write_dump();
    }
    actor.settle = if fault_id.is_some() {
        Settle::Done
    } else {
        Settle::Pending {
            deadline: Instant::now() + options.launch_settle,
        }
    };
    let _ = init_tx.send(Ok(services));

    if shared.faulted.load(Ordering::SeqCst) {
        return;
    }
    actor.run();
}

fn write_panic(sidecar: &Sidecar, fault: &Fault) {
    let _ = sidecar.write_json(
        "last_panic.json",
        &serde_json::to_value(fault).unwrap_or_default(),
    );
}

impl<A: App> Actor<A> {
    fn run(&mut self) {
        loop {
            self.update_idle();
            self.maybe_settle();
            if self.stop || self.shared.faulted.load(Ordering::SeqCst) {
                return;
            }
            let deadline = self.next_deadline();
            if let Some(first) = self.shared.port.mailbox.pop_until(deadline) {
                self.seen += 1;
                self.shared.set_idle(false, self.seen);
                self.handle(first);
                let mut n = 0;
                while n < self.options.drain_max
                    && !self.stop
                    && !self.shared.faulted.load(Ordering::SeqCst)
                {
                    let Some(m) = self.shared.port.mailbox.try_pop() else {
                        break;
                    };
                    self.seen += 1;
                    self.handle(m);
                    n += 1;
                }
                // Handled messages change diagnostics (ring, effects) even when the state is unchanged;
                // in dump mode that is a pending (throttled) diag.json write too.
                if self.dump {
                    self.dump_pending = true;
                }
            }
            if self.stop || self.shared.faulted.load(Ordering::SeqCst) {
                return;
            }
            self.start_effects();
            self.maybe_emit();
            self.maybe_dump();
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let mut d: Option<Instant> = None;
        let mut consider = |t: Instant| d = Some(d.map_or(t, |x| x.min(t)));
        if self.needs_view {
            consider(
                self.last_emit
                    .map_or_else(Instant::now, |l| l + self.options.emit_interval),
            );
        }
        if self.dump && self.dump_pending {
            consider(
                self.last_dump
                    .map_or_else(Instant::now, |l| l + Duration::from_secs(1)),
            );
        }
        if let Settle::Pending { deadline } = self.settle {
            consider(deadline);
        }
        d
    }

    fn handle(&mut self, msg: Msg<A>) {
        match msg {
            Msg::Action(action) => {
                self.last_origin = FaultOrigin::Action;
                self.cx.ring_push(RingKind::Action, variant_name(&action));
                let panic_now = std::mem::take(&mut self.panic_on_action);
                let Actor { app, cx, .. } = self;
                let r = guarded(|| {
                    if panic_now {
                        debug_panic(PanicPoint::Action);
                    }
                    app.on_action(action, cx)
                });
                self.after_handler();
                self.needs_view = true;
                if let Err(c) = r {
                    self.fault(c, FaultOrigin::Action);
                }
            }
            Msg::Event(sender, event) => {
                if sender.as_ref().is_some_and(|s| s.is_cancelled()) {
                    return;
                }
                let from = sender.map(|s| s.id);
                self.last_origin = FaultOrigin::Event;
                self.cx.ring_push(RingKind::Event, variant_name(&event));
                let Actor { app, cx, .. } = self;
                let r = guarded(|| app.on_event(event, from, cx));
                self.after_handler();
                self.needs_view = true;
                if let Err(c) = r {
                    self.fault(c, FaultOrigin::Event);
                }
            }
            Msg::EffectDone(id, outcome) => {
                self.last_origin = FaultOrigin::Effect;
                let entry = self.shared.registry.remove(id);
                let name = entry.as_ref().map(|e| e.name.clone()).unwrap_or_default();
                match outcome {
                    Outcome::Done => self
                        .cx
                        .ring_push(RingKind::EffectEnd, format!("{id} {name} done")),
                    Outcome::Aborted => self
                        .cx
                        .ring_push(RingKind::EffectEnd, format!("{id} {name} aborted")),
                    Outcome::Panicked(c) => {
                        self.cx
                            .ring_push(RingKind::EffectEnd, format!("{id} {name} panicked"));
                        let info = c.clone().into_fault(
                            FaultOrigin::Effect,
                            self.rev,
                            self.cx.new_id().to_string(),
                            self.cx.now(),
                        );
                        write_panic(&self.shared.sidecar, &info);
                        let Actor { app, cx, .. } = self;
                        let r = guarded(|| app.on_effect_panic(&info, id, cx));
                        self.after_handler();
                        self.needs_view = true;
                        match r {
                            Ok(Recovery::Continue) => {}
                            // Same id as the `PanicInfo` the app saw and `last_panic.json`.
                            Ok(Recovery::Fault) => self.fault_with(info),
                            Err(c2) => self.fault(c2, FaultOrigin::Effect),
                        }
                    }
                }
            }
            Msg::Fault(f) => self.fault_with(f),
            Msg::Subscribe(l) => subscribe_now(&self.shared, l),
            Msg::Shutdown => self.stop = true,
        }
    }

    /// Move what the handler produced out of `cx`: commits to the log, cancels to the registry.
    fn after_handler(&mut self) {
        if !self.cx.commits.is_empty() {
            let names: Vec<String> = self
                .cx
                .commits
                .drain(..)
                .map(|op| variant_name(&op.mutation))
                .collect();
            let mut log = crate::lock(&self.shared.commit_log);
            if log.len() < 100_000 {
                log.extend(names);
            }
        }
        for id in std::mem::take(&mut self.cx.cancels) {
            if let Some((abort, name)) = self.shared.registry.cancel(id) {
                self.cx
                    .ring_push(RingKind::EffectCancel, format!("{id} {name}"));
                if let Some(a) = abort {
                    effect::abort_after(&self.handle, a, self.options.cancel_grace);
                }
            }
        }
    }

    fn start_effects(&mut self) {
        if self.shared.faulted.load(Ordering::SeqCst) {
            self.cx.pending.clear();
            return;
        }
        for p in std::mem::take(&mut self.cx.pending) {
            let name = effect::spawn_app_effect::<A>(
                &self.handle,
                &self.shared.port,
                &self.shared.registry,
                &self.services,
                p.id,
                p.kind,
                p.effect,
            );
            let kind = match p.kind {
                EffectKind::Foreground => "foreground",
                EffectKind::Daemon => "daemon",
            };
            self.cx
                .ring_push(RingKind::EffectStart, format!("{} {name} {kind}", p.id));
        }
    }

    fn spawn_debug_panic_effect(&mut self) {
        let id = EffectId(self.cx.next_effect);
        self.cx.next_effect += 1;
        let shared = Arc::new(EffectShared::new(id));
        effect::spawn_future::<A, _>(
            &self.handle,
            &self.shared.port,
            &self.shared.registry,
            id,
            EffectKind::Foreground,
            "RmpDebugPanic".into(),
            shared,
            async { debug_panic(PanicPoint::Effect) },
        );
        self.cx.ring_push(
            RingKind::EffectStart,
            format!("{id} RmpDebugPanic foreground"),
        );
    }

    fn maybe_emit(&mut self) {
        if !self.needs_view || self.shared.faulted.load(Ordering::SeqCst) {
            return;
        }
        if let Some(l) = self.last_emit
            && Instant::now() < l + self.options.emit_interval
        {
            return;
        }
        self.needs_view = false;
        let state = match guarded(|| self.app.view()) {
            Ok(s) => s,
            Err(c) => return self.fault(c, self.last_origin),
        };
        let same = crate::lock(&self.shared.snapshot)
            .as_ref()
            .map(|s| s.state == state)
            .unwrap_or(false);
        if same {
            return;
        }
        self.rev += 1;
        let rev = self.rev;
        let changed = if self.measure {
            self.measure_state(&state)
        } else {
            Vec::new()
        };
        let summary = if changed.is_empty() {
            format!("rev {rev}")
        } else if self.dump {
            // Dump mode: each changed field with its JSON size (spec 6.1, diagnostics ring).
            let sized: Vec<String> = changed
                .iter()
                .map(|n| format!("{n}={}", self.field_sizes.get(n).copied().unwrap_or(0)))
                .collect();
            format!("rev {rev}: {}", sized.join(","))
        } else {
            format!("rev {rev}: {}", changed.join(","))
        };
        self.cx.ring_push(RingKind::Emit, summary);
        {
            let mut slot = crate::lock(&self.shared.listener);
            *crate::lock(&self.shared.snapshot) = Some(Snapshot {
                rev,
                state: state.clone(),
            });
            if let Some(l) = slot.clone()
                && let Err(c) = deliver(|| l.on_state(rev, state))
            {
                *slot = None;
                drop(slot);
                self.cx.ring_push(
                    RingKind::Warn,
                    format!(
                        "listener panicked and was dropped: {} at {}",
                        c.message, c.location
                    ),
                );
            }
        }
        self.last_emit = Some(Instant::now());
        if self.dump {
            self.dump_pending = true;
        }
    }

    /// Serialize the state, record per-field sizes, return the names of fields that changed, and check the
    /// state budget (3.2 rule 3).
    fn measure_state(&mut self, state: &A::State) -> Vec<String> {
        let Ok(Value::Object(map)) = serde_json::to_value(state) else {
            return Vec::new();
        };
        let mut changed = Vec::new();
        let mut total = 0usize;
        let mut patch = 0usize;
        let mut sizes = BTreeMap::new();
        for (k, v) in &map {
            let n = serde_json::to_vec(v).map(|b| b.len()).unwrap_or(0);
            total += n;
            sizes.insert(k.clone(), n);
            let differs = self
                .prev_fields
                .as_ref()
                .map(|p| p.get(k) != Some(v))
                .unwrap_or(true);
            if differs {
                changed.push(k.clone());
                patch += n;
            }
        }
        self.shared
            .state_json_bytes
            .store(total as u64, Ordering::SeqCst);
        if self.prev_fields.is_some() {
            let now = Instant::now();
            for k in &changed {
                if sizes[k] > FIELD_BUDGET {
                    let q = self.budget.big_emits.entry(k.clone()).or_default();
                    q.push_back(now);
                    while q
                        .front()
                        .is_some_and(|t| now.duration_since(*t) > Duration::from_secs(1))
                    {
                        q.pop_front();
                    }
                    if q.len() > 10 && self.budget.warned.insert(format!("field:{k}")) {
                        self.budget_warn(format!(
                            "W_STATE_BUDGET field `{k}` ({} bytes) emitted more than 10 times in one second",
                            sizes[k]
                        ));
                    }
                }
            }
            if patch > PATCH_BUDGET
                && self
                    .budget
                    .warned
                    .insert(format!("patch:{}", changed.join(",")))
            {
                self.budget_warn(format!(
                    "W_STATE_BUDGET one patch was {patch} bytes ({})",
                    changed.join(",")
                ));
            }
        }
        self.prev_fields = Some(map);
        self.field_sizes = sizes;
        changed
    }

    fn budget_warn(&mut self, msg: String) {
        self.cx.ring_push(RingKind::Warn, msg.clone());
        crate::lock(&self.shared.budget_warnings).push(msg);
    }

    fn maybe_dump(&mut self) {
        if !self.dump || !self.dump_pending {
            return;
        }
        if let Some(l) = self.last_dump
            && Instant::now() < l + Duration::from_secs(1)
        {
            return;
        }
        self.write_dump();
    }

    fn write_dump(&mut self) {
        let snap = crate::lock(&self.shared.snapshot).clone();
        if let Some(snap) = snap {
            let state = serde_json::to_value(&snap.state).unwrap_or(Value::Null);
            let v = json!({
                "rev": snap.rev,
                "state": state,
                "json_bytes": self.shared.state_json_bytes.load(Ordering::SeqCst),
                "fields": self.field_sizes,
            });
            let _ = self.shared.sidecar.write_json("state.json", &v);
            let _ = self
                .shared
                .sidecar
                .write_json("diag.json", &self.shared.diagnostics());
        }
        self.last_dump = Some(Instant::now());
        self.dump_pending = false;
    }

    fn write_ready(&self) {
        let _ = self
            .shared
            .sidecar
            .write_json("ready.json", &Value::Object(self.ready.clone()));
    }

    fn is_idle(&self) -> bool {
        self.shared.port.mailbox.depth() == 0
            && self.shared.registry.foreground_active() == 0
            && !self.needs_view
    }

    fn update_idle(&self) {
        let idle = self.is_idle();
        self.shared.set_idle(idle, if idle { self.seen } else { 0 });
    }

    fn maybe_settle(&mut self) {
        let Settle::Pending { deadline } = self.settle else {
            return;
        };
        let settled = if self.is_idle() {
            json!(true)
        } else if Instant::now() >= deadline {
            json!("timeout")
        } else {
            return;
        };
        self.settle = Settle::Done;
        if self.dump {
            self.write_dump();
        }
        self.ready.insert("settled".into(), settled);
        self.ready.insert("rev".into(), json!(self.rev));
        self.write_ready();
    }

    fn fault(&mut self, c: Captured, origin: FaultOrigin) {
        let f = c.into_fault(
            origin,
            self.rev,
            self.cx.new_id().to_string(),
            self.cx.now(),
        );
        self.fault_with(f);
    }

    /// Stop, record and report a fault. `faulted` is set last, so `wait_idle` and the actor loop only see
    /// it once `last_panic.json`, `diag.json` and the listener are done. The first fault wins.
    fn fault_with(&mut self, f: Fault) {
        self.shared.port.stopped.store(true, Ordering::SeqCst);
        self.shared.registry.abort_all();
        let f = {
            let mut slot = crate::lock(&self.shared.fault);
            slot.get_or_insert(f).clone()
        };
        write_panic(&self.shared.sidecar, &f);
        self.cx.ring_push(
            RingKind::Warn,
            format!("fault ({:?}): {}", f.origin, f.message),
        );
        {
            let mut slot = crate::lock(&self.shared.listener);
            if let Some(l) = slot.clone() {
                let f2 = f.clone();
                if let Err(c) = deliver(|| l.on_fault(f2)) {
                    *slot = None;
                    drop(slot);
                    self.cx.ring_push(
                        RingKind::Warn,
                        format!(
                            "listener panicked in on_fault and was dropped: {} at {}",
                            c.message, c.location
                        ),
                    );
                }
            }
        }
        let _ = self
            .shared
            .sidecar
            .write_json("diag.json", &self.shared.diagnostics());
        // Before ready.json exists (a fault in on_start) the constructor writes it with the fault id.
        if !self.ready.is_empty() {
            self.ready.insert("fault".into(), json!(f.id));
            self.ready.insert("settled".into(), json!(true));
            self.ready.insert("rev".into(), json!(self.rev));
            self.write_ready();
        }
        self.settle = Settle::Done;
        self.shared.faulted.store(true, Ordering::SeqCst);
        self.shared.set_idle(true, u64::MAX);
    }
}
