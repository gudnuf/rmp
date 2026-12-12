//! The sync seam: a stamped durable change (see SYNC-IDENTITY.md).

use crate::id::{DeviceId, Id};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Op<M> {
    /// UUIDv7; the idempotency key.
    pub id: Id,
    /// Hybrid logical clock; never goes backwards on one device.
    pub hlc: Hlc,
    pub device: DeviceId,
    /// Not persisted; says why `apply` is being called.
    #[serde(skip, default = "Origin::replay")]
    pub origin: Origin,
    pub mutation: M,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Hlc {
    pub wall_ms: u64,
    pub counter: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Origin {
    Local,
    Replay,
    Remote,
}

impl Origin {
    fn replay() -> Self {
        Origin::Replay
    }
}

impl Hlc {
    /// The next clock value after `self` at wall time `now`.
    pub fn tick(self, now: u64) -> Hlc {
        if now > self.wall_ms {
            Hlc {
                wall_ms: now,
                counter: 0,
            }
        } else {
            Hlc {
                wall_ms: self.wall_ms,
                counter: self.counter + 1,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hlc_is_monotonic_when_wall_clock_stalls_or_regresses() {
        let a = Hlc::default().tick(100);
        let b = a.tick(100);
        let c = b.tick(50);
        let d = c.tick(101);
        assert!(a < b && b < c && c < d);
        assert_eq!(
            c,
            Hlc {
                wall_ms: 100,
                counter: 2
            }
        );
        assert_eq!(
            d,
            Hlc {
                wall_ms: 101,
                counter: 0
            }
        );
    }
}
