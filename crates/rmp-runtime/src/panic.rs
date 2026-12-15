//! Panic containment. One process-wide hook, chained to the previous one. Catch sites set a thread-local
//! guard while they run; inside a guard the hook only records what happened (message, location, thread,
//! backtrace) for the catch site, which builds the `Fault`. Outside any guard (a thread the app spawned
//! itself) the hook writes `last_panic.json` to the first core's sidecar and then lets the previous hook run.

use crate::clock::Timestamp;
use serde::Serialize;
use std::cell::RefCell;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Mutex, Once, OnceLock};
use std::task::{Context, Poll};

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Fault {
    /// UUIDv7.
    pub id: String,
    pub message: String,
    /// `file:line:col`.
    pub location: String,
    pub thread: String,
    pub origin: FaultOrigin,
    /// The last good revision.
    pub rev: u64,
    /// Not sent over the FFI; written to `last_panic.json`.
    pub backtrace: String,
    pub ts: Timestamp,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub enum FaultOrigin {
    Init,
    Start,
    Action,
    Event,
    Apply,
    Effect,
    Ingest,
    Listener,
}

impl FaultOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            FaultOrigin::Init => "Init",
            FaultOrigin::Start => "Start",
            FaultOrigin::Action => "Action",
            FaultOrigin::Event => "Event",
            FaultOrigin::Apply => "Apply",
            FaultOrigin::Effect => "Effect",
            FaultOrigin::Ingest => "Ingest",
            FaultOrigin::Listener => "Listener",
        }
    }
}

/// What the hook saw for one panic.
#[derive(Clone, Debug, Default)]
pub(crate) struct Captured {
    pub message: String,
    pub location: String,
    pub thread: String,
    pub backtrace: String,
    /// The panic happened inside `App::apply` (reported as `FaultOrigin::Apply`).
    pub in_apply: bool,
}

impl Captured {
    pub(crate) fn into_fault(
        self,
        origin: FaultOrigin,
        rev: u64,
        id: String,
        ts: Timestamp,
    ) -> Fault {
        Fault {
            id,
            message: self.message,
            location: self.location,
            thread: self.thread,
            origin: if self.in_apply {
                FaultOrigin::Apply
            } else {
                origin
            },
            rev,
            backtrace: self.backtrace,
            ts,
        }
    }

    /// For a panic payload the hook did not see (resumed unwinds).
    fn from_payload(payload: &(dyn std::any::Any + Send)) -> Self {
        Captured {
            message: payload_str(payload),
            location: String::new(),
            thread: thread_name(),
            backtrace: String::new(),
            in_apply: in_apply(),
        }
    }
}

thread_local! {
    /// `Some(slot)` while a catch site is running on this thread.
    static GUARD: RefCell<Option<Option<Captured>>> = const { RefCell::new(None) };
}

thread_local! {
    /// Depth of `App::apply` calls running on this thread.
    static APPLYING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn in_apply() -> bool {
    APPLYING.try_with(|d| d.get() > 0).unwrap_or(false)
}

/// Marks this thread as inside `App::apply` until dropped (also when unwinding).
pub(crate) struct ApplyScope;

impl ApplyScope {
    pub(crate) fn enter() -> Self {
        APPLYING.with(|d| d.set(d.get() + 1));
        ApplyScope
    }
}

impl Drop for ApplyScope {
    fn drop(&mut self) {
        let _ = APPLYING.try_with(|d| d.set(d.get().saturating_sub(1)));
    }
}

static INSTALL: Once = Once::new();
static FIRST_SIDECAR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

pub(crate) fn install_hook() {
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let captured = Captured {
                message: info
                    .payload_as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| "Box<dyn Any>".to_owned()),
                location: info
                    .location()
                    .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                    .unwrap_or_default(),
                thread: thread_name(),
                backtrace: std::backtrace::Backtrace::force_capture().to_string(),
                in_apply: in_apply(),
            };
            let guarded = GUARD
                .try_with(|g| {
                    let mut g = g.borrow_mut();
                    match g.as_mut() {
                        Some(slot) => {
                            if slot.is_none() {
                                *slot = Some(captured.clone());
                            }
                            true
                        }
                        None => false,
                    }
                })
                .unwrap_or(false);
            if guarded {
                return;
            }
            if let Some(dir) = FIRST_SIDECAR.get().and_then(|m| crate::lock(m).clone()) {
                let fault = captured.into_fault(
                    FaultOrigin::Listener,
                    0,
                    uuid::Uuid::now_v7().to_string(),
                    crate::clock::system_now_ms(),
                );
                let mut v = serde_json::to_value(&fault).unwrap_or_default();
                if let Some(o) = v.as_object_mut() {
                    o.insert("origin".into(), "Unguarded".into());
                }
                let _ = crate::sidecar::write_atomic(
                    &dir.join("last_panic.json"),
                    &serde_json::to_vec_pretty(&v).unwrap_or_default(),
                );
            }
            previous(info);
        }));
    });
}

/// Remember the sidecar of the first core in this process, for unguarded panics.
pub(crate) fn register_sidecar(dir: PathBuf) {
    let slot = FIRST_SIDECAR.get_or_init(|| Mutex::new(None));
    let mut s = crate::lock(slot);
    if s.is_none() {
        *s = Some(dir);
    }
}

fn thread_name() -> String {
    let t = std::thread::current();
    t.name()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{:?}", t.id()))
}

fn payload_str(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "Box<dyn Any>".to_owned()
    }
}

struct GuardScope {
    previous: Option<Option<Captured>>,
}

impl GuardScope {
    fn enter() -> Self {
        let previous = GUARD.with(|g| g.borrow_mut().replace(None));
        GuardScope { previous }
    }
    fn take(&mut self) -> Option<Captured> {
        GUARD.with(|g| g.borrow_mut().as_mut().and_then(Option::take))
    }
}

impl Drop for GuardScope {
    fn drop(&mut self) {
        let prev = self.previous.take();
        GUARD.with(|g| *g.borrow_mut() = prev);
    }
}

/// Run `f` as a catch site.
pub(crate) fn guarded<R>(f: impl FnOnce() -> R) -> Result<R, Captured> {
    let mut scope = GuardScope::enter();
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => Ok(r),
        Err(payload) => Err(scope
            .take()
            .unwrap_or_else(|| Captured::from_payload(&*payload))),
    }
}

/// A future whose every poll is a catch site.
pub(crate) struct CatchUnwind<F> {
    inner: Pin<Box<F>>,
}

impl<F: Future> CatchUnwind<F> {
    pub(crate) fn new(inner: F) -> Self {
        CatchUnwind {
            inner: Box::pin(inner),
        }
    }
}

impl<F: Future> Future for CatchUnwind<F> {
    type Output = Result<F::Output, Captured>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let inner = self.inner.as_mut();
        match guarded(move || inner.poll(cx)) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(v)) => Poll::Ready(Ok(v)),
            Err(c) => Poll::Ready(Err(c)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guarded_captures_message_and_location() {
        install_hook();
        let err = guarded(|| -> u32 { panic!("boom {}", 7) }).unwrap_err();
        assert_eq!(err.message, "boom 7");
        assert!(err.location.contains("panic.rs:"), "{}", err.location);
        assert!(!err.backtrace.is_empty());
        assert_eq!(guarded(|| 5).unwrap(), 5);
    }

    #[test]
    fn nested_guards_restore() {
        install_hook();
        let outer = guarded(|| {
            let inner = guarded(|| panic!("inner")).unwrap_err();
            assert_eq!(inner.message, "inner");
            panic!("outer");
        })
        .unwrap_err();
        assert_eq!(outer.message, "outer");
    }
}
