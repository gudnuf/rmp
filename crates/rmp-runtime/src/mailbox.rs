//! An unbounded MPSC queue that can be waited on from a plain thread (with a timeout) or from async code.
//! `dispatch` must never block, so there is no bound; the depth is reported in diagnostics.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Instant;

pub(crate) struct Mailbox<T> {
    queue: Mutex<VecDeque<T>>,
    cond: Condvar,
    notify: tokio::sync::Notify,
    depth: AtomicUsize,
    pushed: std::sync::atomic::AtomicU64,
}

impl<T> Mailbox<T> {
    pub(crate) fn new() -> Self {
        Mailbox {
            queue: Mutex::new(VecDeque::new()),
            cond: Condvar::new(),
            notify: tokio::sync::Notify::new(),
            depth: AtomicUsize::new(0),
            pushed: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub(crate) fn push(&self, item: T) {
        let mut q = crate::lock(&self.queue);
        q.push_back(item);
        self.depth.store(q.len(), Ordering::SeqCst);
        self.pushed.fetch_add(1, Ordering::SeqCst);
        drop(q);
        self.cond.notify_one();
        self.notify.notify_one();
    }

    pub(crate) fn try_pop(&self) -> Option<T> {
        let mut q = crate::lock(&self.queue);
        let item = q.pop_front();
        self.depth.store(q.len(), Ordering::SeqCst);
        item
    }

    /// Wait until an item arrives or `deadline` passes (`None`: wait forever).
    pub(crate) fn pop_until(&self, deadline: Option<Instant>) -> Option<T> {
        let mut q = crate::lock(&self.queue);
        loop {
            if let Some(item) = q.pop_front() {
                self.depth.store(q.len(), Ordering::SeqCst);
                return Some(item);
            }
            match deadline {
                None => {
                    q = self
                        .cond
                        .wait(q)
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                }
                Some(d) => {
                    let now = Instant::now();
                    if now >= d {
                        return None;
                    }
                    q = self
                        .cond
                        .wait_timeout(q, d - now)
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .0;
                }
            }
        }
    }

    pub(crate) async fn pop_async(&self) -> T {
        loop {
            let notified = self.notify.notified();
            if let Some(item) = self.try_pop() {
                return item;
            }
            notified.await;
        }
    }

    /// Total messages ever pushed.
    pub(crate) fn pushed(&self) -> u64 {
        self.pushed.load(Ordering::SeqCst)
    }

    pub(crate) fn depth(&self) -> usize {
        self.depth.load(Ordering::SeqCst)
    }
}
