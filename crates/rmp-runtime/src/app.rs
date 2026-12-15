//! The `App` trait: what an rmp app implements.

use crate::clock::Clock;
use crate::cx::{Cx, EffectCx};
use crate::id::{DeviceId, EffectId};
use crate::launch::LaunchArgs;
use crate::op::Op;
use crate::panic::Fault;
use crate::secret::SecretStore;
use std::sync::Arc;

pub trait App: Sized + Send + 'static {
    /// Full snapshot handed to native. Also printed as JSON by `drive` and `diag`.
    /// Must serialize as a JSON object (a struct with named fields).
    type State: Clone + PartialEq + serde::Serialize + Send + Sync + 'static;
    /// What native (or a script, or a launch arg) can send.
    type Action: std::fmt::Debug + serde::de::DeserializeOwned + Send + 'static;
    /// Internal messages: effect results, remote changes. Never visible to native.
    type Event: std::fmt::Debug + Send + 'static;
    /// A description of work to do off the actor thread.
    type Effect: std::fmt::Debug + Send + 'static;
    /// A durable change. Apps with nothing durable use `rmp_runtime::NoMutation`.
    type Mutation: std::fmt::Debug
        + Clone
        + serde::Serialize
        + serde::de::DeserializeOwned
        + Send
        + 'static;
    /// Shared handles effects need (HTTP client, read-only DB pool, model handles).
    type Services: Send + Sync + 'static;

    /// Runs on the actor thread while the constructor blocks. Keep it fast.
    fn init(boot: &Boot) -> Result<(Self, Self::Services), InitError>;

    /// Called once after init, still inside the constructor; queue long-running effects here.
    fn on_start(&mut self, _cx: &mut Cx<Self>) {}

    fn on_action(&mut self, action: Self::Action, cx: &mut Cx<Self>);

    /// `from` is the effect that sent the event; `None` for events injected by tests.
    fn on_event(&mut self, event: Self::Event, from: Option<EffectId>, cx: &mut Cx<Self>);

    /// The ONLY place durable data changes. Must be idempotent (the same op twice is a no-op) and must
    /// persist `op` in the journal in the same transaction as the change. Called for local, replayed and
    /// (later) remote ops alike.
    fn apply(&mut self, op: &Op<Self::Mutation>) -> Result<(), ApplyError>;

    /// Stamp, apply and record a local mutation. Provided; do not override.
    fn commit(
        &mut self,
        mutation: Self::Mutation,
        cx: &mut Cx<Self>,
    ) -> Result<Op<Self::Mutation>, ApplyError> {
        let op = cx.stamp(mutation);
        {
            let _scope = crate::panic::ApplyScope::enter();
            self.apply(&op)?;
        }
        cx.committed(&op);
        Ok(op)
    }

    /// Build the snapshot. Must be cheap and must not do IO.
    fn view(&self) -> Self::State;

    /// Execute one effect. May call `cx.send` any number of times (streaming).
    fn run_effect(
        services: Arc<Self::Services>,
        effect: Self::Effect,
        cx: EffectCx<Self>,
    ) -> impl std::future::Future<Output = ()> + Send;

    /// An effect future panicked. Default: fault the core. Return `Continue` after recording the failure
    /// in app state to keep running.
    fn on_effect_panic(
        &mut self,
        _info: &PanicInfo,
        _effect: EffectId,
        _cx: &mut Cx<Self>,
    ) -> Recovery {
        Recovery::Fault
    }

    /// High-rate bytes from native, on the caller's thread. Buffer and return.
    fn ingest(_services: &Self::Services, _stream: u32, _bytes: &[u8]) {}
}

pub struct Boot {
    /// Durable; replaced by a throwaway dir when ephemeral.
    pub data_dir: std::path::PathBuf,
    pub cache_dir: std::path::PathBuf,
    /// App-defined key=value launch args (`rmp-*` keys removed).
    pub args: LaunchArgs,
    pub ephemeral: bool,
    /// Stable per install: `<real data_dir>/rmp/device.json`, UUIDv7.
    pub device_id: DeviceId,
    pub secrets: Arc<dyn SecretStore>,
    pub clock: Clock,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct InitError(pub String);

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ApplyError(pub String);

impl From<String> for InitError {
    fn from(s: String) -> Self {
        InitError(s)
    }
}
impl From<&str> for InitError {
    fn from(s: &str) -> Self {
        InitError(s.to_owned())
    }
}
impl From<String> for ApplyError {
    fn from(s: String) -> Self {
        ApplyError(s)
    }
}
impl From<&str> for ApplyError {
    fn from(s: &str) -> Self {
        ApplyError(s.to_owned())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    Fault,
    Continue,
}

/// A mutation type for apps with nothing durable. It has no values.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum NoMutation {}

pub type PanicInfo = Fault;
