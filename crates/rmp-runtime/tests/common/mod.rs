#![allow(dead_code)]
//! The test app shared by the runtime tests: a file-backed journal exercises every path.

use rmp_runtime::*;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, PartialEq, Debug, Serialize)]
pub struct State {
    pub count: i64,
    pub ticks: u32,
    pub items: Vec<String>,
    pub note: String,
}

#[derive(Debug, Deserialize)]
pub enum Action {
    Inc,
    Same,
    Add {
        title: String,
    },
    Ticker {
        n: u32,
        every_ms: u64,
    },
    StopTicker,
    Burst {
        n: u32,
    },
    Forever,
    PanicHere,
    PanicEffect,
    SlowCancel,
    Blocking,
    /// Commits a mutation whose `apply` panics.
    PanicApply,
    /// Starts an effect that hands a clone of its `EffectCx` to a thread, then finishes; the thread sends
    /// `Event::Tick` 300 ms later.
    LateSender,
}

#[derive(Debug)]
pub enum Event {
    Tick,
    Burst,
    Beat,
}

#[derive(Debug)]
pub enum Effect {
    Ticker { n: u32, every_ms: u64 },
    Burst(u32),
    Forever,
    Heartbeat,
    Panic,
    IgnoreCancel,
    Blocking,
    LateSender,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Mutation {
    CountSet { value: i64 },
    ItemAdded { title: String },
    Poison,
}

pub struct Model {
    pub dir: PathBuf,
    pub count: i64,
    pub ticks: u32,
    pub items: Vec<String>,
    pub applied: std::collections::BTreeSet<String>,
    pub ticker: Option<EffectId>,
    pub note: String,
}

impl Model {
    fn journal(&self) -> PathBuf {
        self.dir.join("journal.jsonl")
    }
}

impl App for Model {
    type State = State;
    type Action = Action;
    type Event = Event;
    type Effect = Effect;
    type Mutation = Mutation;
    type Services = ();

    fn init(boot: &Boot) -> Result<(Self, ()), InitError> {
        let mut m = Model {
            dir: boot.data_dir.clone(),
            count: 0,
            ticks: 0,
            items: vec![],
            applied: Default::default(),
            ticker: None,
            note: String::new(),
        };
        if boot.args.flag("fail-init") {
            return Err(InitError("asked to fail".into()));
        }
        if let Ok(text) = std::fs::read_to_string(m.journal()) {
            for line in text.lines() {
                let op: Op<Mutation> =
                    serde_json::from_str(line).map_err(|e| InitError(e.to_string()))?;
                m.fold(&op);
            }
        }
        Ok((m, ()))
    }

    fn on_start(&mut self, cx: &mut Cx<Self>) {
        cx.daemon(Effect::Heartbeat);
    }

    fn on_action(&mut self, action: Action, cx: &mut Cx<Self>) {
        match action {
            Action::Inc => {
                let v = self.count + 1;
                self.commit(Mutation::CountSet { value: v }, cx).unwrap();
            }
            Action::Same => {}
            Action::Add { title } => {
                self.commit(Mutation::ItemAdded { title }, cx).unwrap();
            }
            Action::Ticker { n, every_ms } => {
                self.ticker = Some(cx.effect(Effect::Ticker { n, every_ms }))
            }
            Action::StopTicker => {
                if let Some(id) = self.ticker.take() {
                    cx.cancel(id)
                }
            }
            Action::Burst { n } => {
                cx.effect(Effect::Burst(n));
            }
            Action::Forever => {
                cx.effect(Effect::Forever);
            }
            Action::PanicHere => panic!("handler exploded"),
            Action::PanicEffect => {
                cx.effect(Effect::Panic);
            }
            Action::SlowCancel => {
                let id = cx.effect(Effect::IgnoreCancel);
                self.ticker = Some(id);
            }
            Action::Blocking => {
                cx.effect(Effect::Blocking);
            }
            Action::PanicApply => {
                let _ = self.commit(Mutation::Poison, cx);
            }
            Action::LateSender => {
                self.ticker = Some(cx.effect(Effect::LateSender));
            }
        }
    }

    fn on_event(&mut self, event: Event, _from: Option<EffectId>, _cx: &mut Cx<Self>) {
        match event {
            Event::Tick => self.ticks += 1,
            Event::Burst => {
                // Real work per event, so a burst spans many real milliseconds: emits must still follow
                // virtual time under TestCore.
                std::thread::sleep(std::time::Duration::from_micros(100));
                self.ticks += 1;
            }
            Event::Beat => {}
        }
    }

    fn apply(&mut self, op: &Op<Mutation>) -> Result<(), ApplyError> {
        if matches!(op.mutation, Mutation::Poison) {
            panic!("apply exploded");
        }
        if self.applied.contains(&op.id.to_string()) {
            return Ok(());
        }
        let line = serde_json::to_string(op).map_err(|e| ApplyError(e.to_string()))?;
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.journal())
            .unwrap();
        writeln!(f, "{line}").unwrap();
        self.fold(op);
        Ok(())
    }

    fn view(&self) -> State {
        State {
            count: self.count,
            ticks: self.ticks,
            items: self.items.clone(),
            note: self.note.clone(),
        }
    }

    fn ingest(_services: &(), _stream: u32, bytes: &[u8]) {
        if bytes == b"boom" {
            panic!("ingest exploded");
        }
    }

    async fn run_effect(_s: Arc<()>, effect: Effect, cx: EffectCx<Self>) {
        match effect {
            Effect::Ticker { n, every_ms } => {
                for _ in 0..n {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(every_ms)) => {}
                        _ = cx.cancelled() => return,
                    }
                    if !cx.send(Event::Tick) {
                        return;
                    }
                }
            }
            Effect::Burst(n) => {
                for _ in 0..n {
                    cx.send(Event::Burst);
                }
            }
            Effect::Forever => std::future::pending::<()>().await,
            Effect::Heartbeat => loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                cx.send(Event::Beat);
            },
            Effect::Panic => panic!("effect exploded"),
            Effect::LateSender => {
                let late = cx.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(300));
                    late.send(Event::Tick);
                });
            }
            Effect::IgnoreCancel => {
                // Ignores cancel; must be aborted after the grace period.
                loop {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    cx.send(Event::Tick);
                }
            }
            Effect::Blocking => {
                let v = cx.blocking(|| 40 + 2).await;
                assert_eq!(v, 42);
                cx.send(Event::Tick);
            }
        }
    }

    fn on_effect_panic(&mut self, info: &PanicInfo, _e: EffectId, _cx: &mut Cx<Self>) -> Recovery {
        if self.items.iter().any(|i| i == "recover") {
            self.note = format!("effect failed: {}", info.message);
            Recovery::Continue
        } else {
            Recovery::Fault
        }
    }
}

impl Model {
    fn fold(&mut self, op: &Op<Mutation>) {
        if !self.applied.insert(op.id.to_string()) {
            return;
        }
        match &op.mutation {
            Mutation::CountSet { value } => self.count = *value,
            Mutation::ItemAdded { title } => self.items.push(title.clone()),
            Mutation::Poison => {}
        }
    }
}
