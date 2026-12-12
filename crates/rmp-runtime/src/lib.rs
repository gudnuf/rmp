//! rmp-runtime: the runtime an rmp app's Rust core depends on.
//!
//! One actor thread owns the app model. Native sends actions (fire-and-forget); the actor mutates the
//! model, builds a full `State` snapshot with `view()`, and emits it with a revision number when it changed.
//! Slow or async work is an `Effect` value run on a tokio pool; its results come back as `Event`s. Durable
//! changes are `Mutation` values stamped into `Op`s and applied in one place. Panics never cross the FFI
//! and never kill the process: a panic in the actor is a fault, recorded on disk.
//!
//! See `docs/runtime.md` in the rmp repository.

// `CoreError::Faulted(Fault)` is the spec's API shape (M1-SPEC 6); faults are rare and not hot-path.
#![allow(clippy::result_large_err)]

mod app;
mod clock;
#[path = "core.rs"]
mod core_impl;
mod cx;
mod diag;
mod drive;
mod effect;
mod id;
mod launch;
mod mailbox;
mod op;
mod panic;
mod secret;
mod sidecar;
#[cfg(feature = "testing")]
mod testing;

pub use app::{App, ApplyError, Boot, InitError, NoMutation, PanicInfo, Recovery};
pub use clock::{Clock, Timestamp, VIRTUAL_EPOCH_MS};
pub use core_impl::{
    Core, CoreConfig, CoreError, CoreInfo, Host, Listener, Options, RUNTIME_VERSION, Snapshot,
};
pub use cx::{Cx, EffectCx};
pub use diag::{RingEntry, RingKind, variant_name};
pub use drive::drive_main;
pub use effect::{EffectKind, EffectSummary};
pub use id::{DeviceId, EffectId, Id};
pub use launch::LaunchArgs;
pub use op::{Hlc, Op, Origin};
pub use panic::{Fault, FaultOrigin};
pub use secret::{MemorySecretStore, SecretError, SecretStore};
#[cfg(feature = "testing")]
pub use testing::TestCore;
/// The tokio the runtime runs effects on, for apps that need its APIs inside `run_effect`.
pub use tokio;

/// Poison-tolerant lock: a panic while a lock was held never makes the next caller panic.
pub(crate) fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
