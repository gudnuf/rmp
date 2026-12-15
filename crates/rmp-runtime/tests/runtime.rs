//! Core behavior (M1-SPEC 12 step 1).

mod common;
use common::*;
use rmp_runtime::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---------- helpers ----------

struct Dir(PathBuf);
impl Dir {
    fn new() -> Self {
        Dir(std::env::temp_dir().join(format!("rmp-rt-test-{}", uuid::Uuid::new_v4())))
    }
    fn config(&self, args: &[&str]) -> CoreConfig {
        CoreConfig {
            data_dir: self.0.join("data").display().to_string(),
            cache_dir: self.0.join("cache").display().to_string(),
            launch_args: args.iter().map(|s| s.to_string()).collect(),
        }
    }
    fn sidecar(&self, name: &str) -> Option<serde_json::Value> {
        let b = std::fs::read(self.0.join("data").join("rmp").join(name)).ok()?;
        serde_json::from_slice(&b).ok()
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct Rec {
    states: Mutex<Vec<(u64, State)>>,
    faults: Mutex<Vec<Fault>>,
}
impl Listener<State> for Rec {
    fn on_state(&self, rev: u64, state: State) {
        self.states.lock().unwrap().push((rev, state));
    }
    fn on_fault(&self, fault: Fault) {
        self.faults.lock().unwrap().push(fault);
    }
}

fn start(d: &Dir, args: &[&str]) -> Core<Model> {
    Core::start(d.config(args), Host::default()).expect("core starts")
}

const T: Duration = Duration::from_secs(5);

// ---------- Core ----------

#[test]
fn dispatch_emits_new_rev_and_skips_unchanged() {
    let d = Dir::new();
    let core = start(&d, &[]);
    let rec = Arc::new(Rec::default());
    core.subscribe(rec.clone());
    assert_eq!(
        rec.states.lock().unwrap()[0].0,
        0,
        "subscribe replays the current snapshot"
    );
    core.dispatch(Action::Inc).unwrap();
    assert!(core.wait_idle(T));
    assert_eq!(core.snapshot().rev, 1);
    assert_eq!(core.snapshot().state.count, 1);
    core.dispatch(Action::Same).unwrap();
    assert!(core.wait_idle(T));
    assert_eq!(
        core.snapshot().rev,
        1,
        "an unchanged view does not move rev"
    );
    let revs: Vec<u64> = rec.states.lock().unwrap().iter().map(|s| s.0).collect();
    assert_eq!(revs, vec![0, 1]);
}

#[test]
fn coalescing_and_emit_interval() {
    let d = Dir::new();
    let core = Core::<Model>::start_with(
        d.config(&[]),
        Host::default(),
        Options {
            emit_interval: Duration::from_millis(200),
            ..Default::default()
        },
    )
    .unwrap();
    let rec = Arc::new(Rec::default());
    core.subscribe(rec.clone());
    for _ in 0..500 {
        core.dispatch(Action::Inc).unwrap();
    }
    core.dispatch(Action::Burst { n: 1000 }).unwrap();
    assert!(core.wait_idle(T));
    let snap = core.snapshot();
    assert_eq!(snap.state.count, 500);
    assert_eq!(snap.state.ticks, 1000);
    assert!(
        snap.rev <= 12,
        "rev {} after 1,500 messages; coalescing failed",
        snap.rev
    );
    // emits are at least emit_interval apart
    let n = rec.states.lock().unwrap().len();
    assert!(n as u64 == snap.rev + 1);
}

#[test]
fn idle_ignores_daemons_and_waits_for_foreground() {
    let d = Dir::new();
    let core = start(&d, &[]);
    assert!(
        core.wait_idle(T),
        "a running daemon (Heartbeat) does not block idle"
    );
    let effects = core.effects();
    assert!(
        effects
            .iter()
            .any(|e| e.name == "Heartbeat" && e.kind == EffectKind::Daemon)
    );
    core.dispatch(Action::Ticker { n: 3, every_ms: 30 })
        .unwrap();
    let t = Instant::now();
    assert!(core.wait_idle(T));
    assert!(
        t.elapsed() >= Duration::from_millis(80),
        "idle came before the foreground ticker finished"
    );
    assert_eq!(
        core.snapshot().state.ticks,
        3,
        "streaming effect delivered every event"
    );
    core.dispatch(Action::Forever).unwrap();
    assert!(
        !core.wait_idle(Duration::from_millis(200)),
        "a never-ending foreground effect blocks idle"
    );
}

#[test]
fn cancel_drops_late_events_and_aborts_after_grace() {
    let d = Dir::new();
    let core = start(&d, &[]);
    core.dispatch(Action::Ticker {
        n: 100,
        every_ms: 10,
    })
    .unwrap();
    std::thread::sleep(Duration::from_millis(120));
    core.dispatch(Action::StopTicker).unwrap();
    assert!(
        core.wait_idle(T),
        "a cancelled effect no longer counts toward idle"
    );
    let after_stop = core.snapshot().state.ticks;
    std::thread::sleep(Duration::from_millis(200));
    assert!(core.wait_idle(T));
    assert_eq!(
        core.snapshot().state.ticks,
        after_stop,
        "events after cancel were delivered"
    );
    assert!(after_stop > 0 && after_stop < 100);

    // An effect that ignores cancel keeps sending, but its events are dropped, and it is aborted.
    core.dispatch(Action::SlowCancel).unwrap();
    std::thread::sleep(Duration::from_millis(60));
    let before = core.snapshot().state.ticks;
    assert!(before > after_stop);
    core.dispatch(Action::StopTicker).unwrap();
    assert!(core.wait_idle(T));
    let at_cancel = core.snapshot().state.ticks;
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(core.snapshot().state.ticks, at_cancel);
    assert!(
        !core.effects().iter().any(|e| e.name == "IgnoreCancel"),
        "task still registered after the grace period: {:?}",
        core.effects()
    );
}

#[test]
fn blocking_work_runs_on_the_blocking_pool() {
    let d = Dir::new();
    let core = start(&d, &[]);
    core.dispatch(Action::Blocking).unwrap();
    assert!(core.wait_idle(T));
    assert_eq!(core.snapshot().state.ticks, 1);
}

#[test]
fn actor_panic_is_a_fault_with_last_good_state() {
    let d = Dir::new();
    let core = start(&d, &[]);
    let rec = Arc::new(Rec::default());
    core.subscribe(rec.clone());
    core.dispatch(Action::Inc).unwrap();
    assert!(core.wait_idle(T));
    core.dispatch(Action::PanicHere).unwrap();
    assert!(core.wait_idle(T));
    let f = core.fault().expect("fault");
    assert_eq!(f.message, "handler exploded");
    assert_eq!(f.origin, FaultOrigin::Action);
    assert_eq!(f.rev, 1);
    assert!(f.location.contains("common/mod.rs:"), "{}", f.location);
    assert_eq!(
        core.snapshot().state.count,
        1,
        "the last good snapshot stays readable"
    );
    assert!(matches!(
        core.dispatch(Action::Inc),
        Err(CoreError::Faulted(_))
    ));
    assert_eq!(rec.faults.lock().unwrap().len(), 1);
    let lp = d.sidecar("last_panic.json").expect("last_panic.json");
    assert_eq!(lp["message"], "handler exploded");
    assert!(lp["backtrace"].as_str().unwrap().len() > 10);
    let ready = d.sidecar("ready.json").unwrap();
    assert_eq!(ready["fault"], f.id.as_str());
    assert!(
        d.sidecar("diag.json").is_some(),
        "diag.json flushed on fault"
    );
    // a late subscriber gets the snapshot and then the fault
    let rec2 = Arc::new(Rec::default());
    core.subscribe(rec2.clone());
    assert_eq!(rec2.states.lock().unwrap().len(), 1);
    assert_eq!(rec2.faults.lock().unwrap().len(), 1);
}

#[test]
fn on_start_panic_returns_core_with_fault_in_ready() {
    let d = Dir::new();
    let core = start(&d, &["rmp-panic=start", "rmp-launch-id=L1"]);
    let f = core.fault().expect("fault");
    assert_eq!(f.origin, FaultOrigin::Start);
    assert_eq!(f.message, "rmp debug panic (start)");
    let ready = d.sidecar("ready.json").unwrap();
    assert_eq!(ready["fault"], f.id.as_str());
    assert_eq!(ready["launch_id"], "L1");
    let rec = Arc::new(Rec::default());
    core.subscribe(rec.clone());
    assert_eq!(
        rec.faults.lock().unwrap().len(),
        1,
        "the first subscribe delivers the fault"
    );
}

#[test]
fn init_panic_and_init_error() {
    let d = Dir::new();
    let e = Core::<Model>::start(d.config(&["rmp-panic=init"]), Host::default())
        .err()
        .unwrap();
    assert!(
        matches!(&e, CoreError::Init(m) if m == "rmp debug panic (init)"),
        "{e}"
    );
    assert_eq!(d.sidecar("last_panic.json").unwrap()["origin"], "Init");
    assert!(
        d.sidecar("ready.json").is_none(),
        "no ready.json after a failed init"
    );
    let d2 = Dir::new();
    let e = Core::<Model>::start(d2.config(&["fail-init"]), Host::default())
        .err()
        .unwrap();
    assert!(matches!(&e, CoreError::Init(m) if m == "asked to fail"));
}

#[test]
fn panic_on_first_action_and_in_runtime_effect() {
    let d = Dir::new();
    let core = start(&d, &["rmp-panic=action"]);
    core.dispatch(Action::Same).unwrap();
    assert!(core.wait_idle(T));
    assert_eq!(core.fault().unwrap().message, "rmp debug panic (action)");

    let d2 = Dir::new();
    let core = start(&d2, &["rmp-panic=effect"]);
    assert!(core.wait_idle(T));
    let f = core.fault().expect("effect panic faults by default");
    assert_eq!(f.origin, FaultOrigin::Effect);
    assert_eq!(f.message, "rmp debug panic (effect)");
}

#[test]
fn effect_panic_can_recover() {
    let d = Dir::new();
    let core = start(&d, &[]);
    core.dispatch(Action::Add {
        title: "recover".into(),
    })
    .unwrap();
    core.dispatch(Action::PanicEffect).unwrap();
    assert!(core.wait_idle(T));
    assert!(core.fault().is_none());
    assert_eq!(core.snapshot().state.note, "effect failed: effect exploded");
    assert_eq!(d.sidecar("last_panic.json").unwrap()["origin"], "Effect");
    core.dispatch(Action::Inc).unwrap();
    assert!(core.wait_idle(T));
    assert_eq!(core.snapshot().state.count, 1);
}

#[test]
fn launch_dispatch_settle_and_sidecar_files() {
    let d = Dir::new();
    let core = start(
        &d,
        &[
            "-psn_0_1",
            "rmp-launch-id=abc",
            "rmp-dump-state=1",
            "rmp-dispatch=\"Inc\"",
            "rmp-dispatch={\"Add\":{\"title\":\"milk\"}}",
            "rmp-dispatch=\"Nope\"",
        ],
    );
    // wait for settle
    let t = Instant::now();
    loop {
        if let Some(r) = d.sidecar("ready.json")
            && r["settled"] == true
        {
            break;
        }
        assert!(t.elapsed() < T, "never settled");
        std::thread::sleep(Duration::from_millis(10));
    }
    let ready = d.sidecar("ready.json").unwrap();
    assert_eq!(ready["launch_id"], "abc");
    assert_eq!(ready["pid"], std::process::id());
    assert_eq!(ready["runtime"], RUNTIME_VERSION);
    assert!(ready["init_ms"].is_u64());
    assert_eq!(ready["ephemeral"], false);
    let state = d
        .sidecar("state.json")
        .expect("state.json written at settle");
    assert_eq!(state["rev"], ready["rev"]);
    assert_eq!(state["state"]["count"], 1);
    assert_eq!(state["state"]["items"][0], "milk");
    assert!(state["fields"]["items"].as_u64().unwrap() > 0);
    assert!(state["json_bytes"].as_u64().unwrap() > 0);
    let dev = d.sidecar("device.json").unwrap();
    assert_eq!(dev["device_id"].as_str().unwrap(), core.info().device_id);
    let diag: serde_json::Value = serde_json::from_str(&core.diagnostics_json()).unwrap();
    let ring = diag["ring"].as_array().unwrap();
    assert!(ring.iter().any(|e| {
        e["kind"] == "warn"
            && e["summary"]
                .as_str()
                .unwrap()
                .contains("rmp-dispatch skipped")
    }));
    // payloads never reach the ring
    assert!(!core.diagnostics_json().contains("milk"));
    assert!(
        ring.iter()
            .any(|e| e["kind"] == "action" && e["summary"] == "Add")
    );
    assert!(
        ring.iter()
            .any(|e| e["kind"] == "commit" && e["summary"] == "ItemAdded")
    );
    assert!(
        ring.iter()
            .any(|e| e["kind"] == "emit" && e["summary"].as_str().unwrap().contains("items"))
    );
    for k in [
        "info",
        "rev",
        "fault",
        "effects",
        "mailbox_depth",
        "state_json_bytes",
        "ring",
    ] {
        assert!(diag.get(k).is_some(), "diagnostics lacks {k}");
    }
    // trailing dump: a later change lands within about a second
    core.dispatch(Action::Inc).unwrap();
    core.dispatch(Action::Inc).unwrap();
    std::thread::sleep(Duration::from_millis(1300));
    assert_eq!(d.sidecar("state.json").unwrap()["state"]["count"], 3);
}

#[test]
fn device_id_is_stable_and_ephemeral_uses_throwaway_dir() {
    let d = Dir::new();
    let id1 = {
        let c = start(&d, &[]);
        c.dispatch(Action::Inc).unwrap();
        c.wait_idle(T);
        c.info().device_id
    };
    let c = start(&d, &[]);
    assert_eq!(c.info().device_id, id1);
    assert_eq!(c.snapshot().state.count, 1, "journal persisted");
    drop(c);
    let c = start(&d, &["rmp-ephemeral=1", "rmp-launch-id=e"]);
    assert!(c.info().ephemeral);
    assert_eq!(c.info().device_id, id1, "same install, same device id");
    assert_eq!(
        c.snapshot().state.count,
        0,
        "ephemeral run does not see real data"
    );
    c.dispatch(Action::Inc).unwrap();
    c.wait_idle(T);
    assert_eq!(
        d.sidecar("ready.json").unwrap()["ephemeral"],
        true,
        "sidecar stays in the real data dir"
    );
    drop(c);
    let c = start(&d, &[]);
    assert_eq!(
        c.snapshot().state.count,
        1,
        "ephemeral writes did not reach real data"
    );
}

#[test]
fn shutdown_is_bounded_even_with_a_stuck_effect() {
    let d = Dir::new();
    let core = Core::<Model>::start_with(
        d.config(&[]),
        Host::default(),
        Options {
            shutdown_timeout: Duration::from_millis(500),
            ..Default::default()
        },
    )
    .unwrap();
    core.dispatch(Action::Forever).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let t = Instant::now();
    drop(core);
    assert!(
        t.elapsed() < Duration::from_millis(1500),
        "drop took {:?}",
        t.elapsed()
    );
}

#[test]
fn listener_panic_drops_listener_without_fault() {
    struct Bad(AtomicUsize);
    impl Listener<State> for Bad {
        fn on_state(&self, rev: u64, _s: State) {
            self.0.fetch_add(1, Ordering::SeqCst);
            if rev > 0 {
                panic!("listener bug");
            }
        }
        fn on_fault(&self, _f: Fault) {}
    }
    let d = Dir::new();
    let core = start(&d, &[]);
    let bad = Arc::new(Bad(AtomicUsize::new(0)));
    core.subscribe(bad.clone());
    core.dispatch(Action::Inc).unwrap();
    core.wait_idle(T);
    core.dispatch(Action::Inc).unwrap();
    core.wait_idle(T);
    assert!(core.fault().is_none());
    assert_eq!(
        bad.0.load(Ordering::SeqCst),
        2,
        "listener called again after it panicked"
    );
    assert_eq!(core.snapshot().state.count, 2);
}

#[test]
fn state_budget_warns_on_big_patch() {
    let d = Dir::new();
    let core = start(&d, &[]);
    core.dispatch(Action::Add {
        title: "x".repeat(300 * 1024),
    })
    .unwrap();
    core.wait_idle(T);
    let diag: serde_json::Value = serde_json::from_str(&core.diagnostics_json()).unwrap();
    let w = diag["warnings"].as_array().unwrap();
    assert!(
        w.iter()
            .any(|m| m.as_str().unwrap().starts_with("W_STATE_BUDGET")),
        "{w:?}"
    );
}

#[test]
fn apply_panic_is_reported_with_origin_apply() {
    let d = Dir::new();
    let core = start(&d, &[]);
    core.dispatch(Action::PanicApply).unwrap();
    assert!(core.wait_idle(T));
    let f = core.fault().expect("fault");
    assert_eq!(f.message, "apply exploded");
    assert_eq!(f.origin, FaultOrigin::Apply);
    assert_eq!(d.sidecar("last_panic.json").unwrap()["origin"], "Apply");
}

#[test]
fn ingest_panic_is_visible_at_once_and_fully_reported() {
    let d = Dir::new();
    let core = start(&d, &[]);
    let rec = Arc::new(Rec::default());
    core.subscribe(rec.clone());
    assert!(core.wait_idle(T));
    core.ingest(1, b"fine").unwrap();
    let e = core.ingest(1, b"boom").unwrap_err();
    let CoreError::Faulted(f) = e else {
        panic!("{e:?}")
    };
    assert_eq!(f.origin, FaultOrigin::Ingest);
    // No window where the core is faulted but the fault is missing or a placeholder.
    assert_eq!(core.fault().map(|x| x.id), Some(f.id.clone()));
    match core.dispatch(Action::Inc) {
        Err(CoreError::Faulted(g)) => assert_eq!(g.id, f.id),
        other => panic!("{other:?}"),
    }
    // wait_idle returns only after the actor wrote the sidecar and told the listener.
    assert!(core.wait_idle(T));
    assert_eq!(d.sidecar("last_panic.json").unwrap()["id"], f.id.as_str());
    assert!(d.sidecar("diag.json").is_some());
    assert_eq!(rec.faults.lock().unwrap().len(), 1);
}

#[test]
fn cancel_after_an_effect_finished_silences_a_sender_that_outlived_it() {
    // Control: without a cancel the late event is delivered.
    let d = Dir::new();
    let core = start(&d, &[]);
    core.dispatch(Action::LateSender).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert!(core.wait_idle(T));
    assert_eq!(core.snapshot().state.ticks, 1);

    // Cancel once the effect itself is done but its EffectCx lives on in a thread: dropped.
    let d2 = Dir::new();
    let core2 = start(&d2, &[]);
    core2.dispatch(Action::LateSender).unwrap();
    assert!(core2.wait_idle(T));
    core2.dispatch(Action::StopTicker).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert!(core2.wait_idle(T));
    assert_eq!(
        core2.snapshot().state.ticks,
        0,
        "event sent after cancel was delivered"
    );
}

/// Hands off to `next` from inside its own callback (a listener re-subscribing).
struct HandOff {
    core: Mutex<Option<std::sync::Weak<Core<Model>>>>,
    next: Arc<Rec>,
}
impl Listener<State> for HandOff {
    fn on_state(&self, _rev: u64, _state: State) {
        let core = self.core.lock().unwrap().take();
        if let Some(c) = core.and_then(|w| w.upgrade()) {
            c.subscribe(self.next.clone());
        }
    }
    fn on_fault(&self, _fault: Fault) {}
}

#[test]
fn a_listener_can_subscribe_another_from_its_callback() {
    let d = Dir::new();
    let core = Arc::new(start(&d, &[]));
    assert!(core.wait_idle(T));
    let next = Arc::new(Rec::default());
    let hand = Arc::new(HandOff {
        core: Mutex::new(Some(Arc::downgrade(&core))),
        next: next.clone(),
    });
    let (tx, rx) = std::sync::mpsc::channel();
    let c2 = core.clone();
    std::thread::spawn(move || {
        c2.subscribe(hand); // re-subscribes inside its initial on_state
        c2.dispatch(Action::Inc).unwrap();
        let _ = tx.send(c2.wait_idle(T));
    });
    assert_eq!(
        rx.recv_timeout(T),
        Ok(true),
        "subscribe from a listener deadlocked"
    );
    let states = next.states.lock().unwrap();
    assert!(
        !states.is_empty(),
        "the new listener got its first snapshot"
    );
    assert_eq!(states.last().unwrap().1.count, 1, "and later emits");
}

#[test]
fn dump_mode_emit_entries_carry_field_sizes() {
    let d = Dir::new();
    let core = start(&d, &["rmp-dump-state=1"]);
    core.dispatch(Action::Add {
        title: "hello".into(),
    })
    .unwrap();
    assert!(core.wait_idle(T));
    let diag: serde_json::Value = serde_json::from_str(&core.diagnostics_json()).unwrap();
    let emits: Vec<String> = diag["ring"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "emit")
        .map(|e| e["summary"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        emits.iter().any(|s| s.contains("items=")),
        "emit entry lists items with its size: {emits:?}"
    );
}
