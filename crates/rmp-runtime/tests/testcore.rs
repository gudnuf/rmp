//! TestCore behavior. Its own binary: a test that panics on purpose must not land in a Core's sidecar.

mod common;
use common::*;
use rmp_runtime::*;
use std::time::Duration;

// ---------- TestCore ----------

#[test]
fn testcore_effects_are_values_until_run() {
    let mut t = TestCore::<Model>::new();
    assert_eq!(t.effects().len(), 1, "Heartbeat daemon queued by on_start");
    t.take_effects();
    t.dispatch(Action::Ticker {
        n: 5,
        every_ms: 100,
    });
    assert!(matches!(t.effects(), [Effect::Ticker { n: 5, .. }]));
    let before = t.app().ticks;
    assert_eq!(before, 0);
    let t0 = t.state();
    t.run_effects();
    assert_eq!(t.state().ticks, 5);
    assert_ne!(t0, t.state());
}

#[test]
fn testcore_virtual_clock_and_deterministic_ids() {
    let mut a = TestCore::<Model>::new();
    let mut b = TestCore::<Model>::new();
    a.dispatch(Action::Inc);
    b.dispatch(Action::Inc);
    assert_eq!(a.committed()[0].id, b.committed()[0].id, "ids are seeded");
    assert_eq!(a.committed()[0].hlc.wall_ms, VIRTUAL_EPOCH_MS);
    a.advance(Duration::from_secs(10));
    a.dispatch(Action::Inc);
    assert_eq!(a.committed()[1].hlc.wall_ms, VIRTUAL_EPOCH_MS + 10_000);
    a.dispatch(Action::Inc);
    assert_eq!(
        a.committed()[2].hlc.counter,
        1,
        "same wall time bumps the counter"
    );
}

#[test]
fn testcore_coalesces_a_burst() {
    let mut t = TestCore::<Model>::new();
    t.take_effects();
    let rev0 = t.rev();
    t.dispatch(Action::Burst { n: 1000 });
    let rev1 = t.rev();
    assert_eq!(rev1, rev0, "dispatch only queued the effect");
    t.run_effects();
    assert_eq!(t.state().ticks, 1000);
    assert!(
        t.rev() - rev1 <= 3,
        "1,000 events raised rev by {}",
        t.rev() - rev1
    );
}

#[test]
fn testcore_cancel_then_late_tick_ignored() {
    let mut t = TestCore::<Model>::new();
    t.take_effects();
    t.dispatch(Action::Ticker {
        n: 3,
        every_ms: 100,
    });
    t.dispatch(Action::StopTicker);
    assert!(
        t.effects().is_empty(),
        "cancelling a queued effect removes it"
    );
    t.run_effects();
    assert_eq!(t.state().ticks, 0);
}

#[test]
fn testcore_restart_and_replay() {
    let mut t = TestCore::<Model>::new();
    t.take_effects();
    t.dispatch(Action::Inc)
        .dispatch(Action::Add { title: "a".into() })
        .dispatch(Action::Inc);
    t.restart();
    assert_eq!(t.state().count, 2);
    assert_eq!(t.state().items, vec!["a"]);
    assert_eq!(t.committed().len(), 3);
    t.assert_replay_equivalent();
    t.assert_state_budget(1024);
}

#[test]
#[should_panic(expected = "effect never finished")]
fn testcore_never_ending_foreground_effect_fails_the_test() {
    let mut t = TestCore::<Model>::new();
    t.dispatch(Action::Forever);
    t.run_effects();
}

#[test]
fn testcore_daemon_runs_alongside() {
    let mut t = TestCore::<Model>::new();
    t.dispatch(Action::Ticker {
        n: 2,
        every_ms: 100,
    });
    t.run_effects(); // runs Heartbeat (daemon) and the ticker; returns when the ticker is done
    assert_eq!(t.state().ticks, 2);
}

#[test]
fn testcore_honours_rmp_dispatch_launch_args() {
    let t = TestCore::<Model>::with_args(&[r#"rmp-dispatch="Inc""#, r#"rmp-dispatch="Inc""#]);
    assert_eq!(
        t.state().count,
        2,
        "rmp-dispatch actions run after on_start, like Core"
    );
}
