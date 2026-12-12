//! A panic on a thread the app spawned itself (outside any catch site) is written to the first core's
//! sidecar, and the default hook still runs. Its own test binary, so this core is the process's first.

use rmp_runtime::*;
use std::sync::Arc;

struct M;
impl App for M {
    type State = u8;
    type Action = ();
    type Event = ();
    type Effect = ();
    type Mutation = NoMutation;
    type Services = ();
    fn init(_b: &Boot) -> Result<(Self, ()), InitError> {
        Ok((M, ()))
    }
    fn on_action(&mut self, _a: (), _cx: &mut Cx<Self>) {}
    fn on_event(&mut self, _e: (), _f: Option<EffectId>, _cx: &mut Cx<Self>) {}
    fn apply(&mut self, _op: &Op<NoMutation>) -> Result<(), ApplyError> {
        Ok(())
    }
    fn view(&self) -> u8 {
        0
    }
    async fn run_effect(_s: Arc<()>, _e: (), _cx: EffectCx<Self>) {}
}

#[test]
fn unguarded_thread_panic_writes_last_panic() {
    let dir = std::env::temp_dir().join(format!("rmp-unguarded-{}", uuid::Uuid::new_v4()));
    let core = Core::<M>::start(
        CoreConfig {
            data_dir: dir.join("data").display().to_string(),
            cache_dir: dir.join("cache").display().to_string(),
            launch_args: vec![],
        },
        Host::default(),
    )
    .unwrap();
    let r = std::thread::spawn(|| panic!("stray thread")).join();
    assert!(
        r.is_err(),
        "the default behavior continues: the thread still unwinds"
    );
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("data/rmp/last_panic.json")).unwrap())
            .unwrap();
    assert_eq!(v["message"], "stray thread");
    assert_eq!(v["origin"], "Unguarded");
    assert!(
        core.fault().is_none(),
        "a stray thread is not a fault of the core"
    );
    drop(core);
    let _ = std::fs::remove_dir_all(&dir);
}
