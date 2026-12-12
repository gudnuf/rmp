//! The diagnostics ring. Payloads are never recorded: actions, events, mutations and effects appear by
//! variant name only, so secrets inside them do not leak into `diag.json`.

use crate::clock::Timestamp;
use serde::Serialize;
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RingKind {
    Action,
    Event,
    Commit,
    EffectStart,
    EffectEnd,
    EffectCancel,
    Emit,
    Log,
    Warn,
}

#[derive(Clone, Debug, Serialize)]
pub struct RingEntry {
    pub ts: Timestamp,
    pub kind: RingKind,
    pub summary: String,
}

#[derive(Debug)]
pub(crate) struct Ring {
    cap: usize,
    entries: VecDeque<RingEntry>,
}

impl Ring {
    pub(crate) fn new(cap: usize) -> Self {
        Ring {
            cap: cap.max(1),
            entries: VecDeque::new(),
        }
    }

    pub(crate) fn push(&mut self, ts: Timestamp, kind: RingKind, summary: impl Into<String>) {
        if self.entries.len() == self.cap {
            self.entries.pop_front();
        }
        self.entries.push_back(RingEntry {
            ts,
            kind,
            summary: summary.into(),
        });
    }

    pub(crate) fn entries(&self) -> Vec<RingEntry> {
        self.entries.iter().cloned().collect()
    }
}

/// `AddItem { title: "x" }` → `AddItem`; `Tick(3)` → `Tick`; `Increment` → `Increment`.
pub fn variant_name(value: &impl std::fmt::Debug) -> String {
    let s = format!("{value:?}");
    let end = s.find(['(', '{', ' ']).unwrap_or(s.len());
    s[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    #[allow(dead_code)]
    enum E {
        Increment,
        AddItem { title: String },
        Tick(u32),
    }

    #[test]
    fn variant_names_drop_payloads() {
        assert_eq!(variant_name(&E::Increment), "Increment");
        assert_eq!(
            variant_name(&E::AddItem {
                title: "secret".into()
            }),
            "AddItem"
        );
        assert_eq!(variant_name(&E::Tick(3)), "Tick");
    }

    #[test]
    fn ring_is_bounded() {
        let mut r = Ring::new(2);
        r.push(1, RingKind::Log, "a");
        r.push(2, RingKind::Log, "b");
        r.push(3, RingKind::Log, "c");
        let e = r.entries();
        assert_eq!(e.len(), 2);
        assert_eq!(e[0].summary, "b");
    }
}
