//! Identifiers: UUIDv7 ids (deterministic under `TestCore`), device ids, effect ids.

use serde::{Deserialize, Serialize};
use std::fmt;

/// A UUIDv7. Display is hyphenated lowercase.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Id(pub uuid::Uuid);

/// Stable per install (`<data_dir>/rmp/device.json`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceId(pub uuid::Uuid);

/// Identifies one effect within one core.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EffectId(pub u64);

macro_rules! uuid_fmt {
    ($t:ty) => {
        impl fmt::Display for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0.hyphenated(), f)
            }
        }
        impl fmt::Debug for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($t), self.0.hyphenated())
            }
        }
    };
}
uuid_fmt!(Id);
uuid_fmt!(DeviceId);

impl fmt::Display for EffectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::str::FromStr for Id {
    type Err = uuid::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        uuid::Uuid::parse_str(s).map(Id)
    }
}

/// UUIDv7 generator. Ids from one generator are strictly increasing: within one millisecond the 12-bit
/// `rand_a` field counts up. The 62 random bits come from a splitmix64 stream, seeded randomly in production
/// and with a constant under `TestCore`.
#[derive(Debug, Clone)]
pub(crate) struct IdGen {
    state: u64,
    last_ms: u64,
    counter: u16,
}

impl IdGen {
    pub(crate) fn random() -> Self {
        let seed = uuid::Uuid::new_v4().as_u64_pair().0;
        Self::seeded(seed)
    }

    pub(crate) fn seeded(seed: u64) -> Self {
        IdGen {
            state: seed,
            last_ms: 0,
            counter: 0,
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub(crate) fn next_uuid(&mut self, now_ms: u64) -> uuid::Uuid {
        let ms = now_ms.max(self.last_ms);
        if ms == self.last_ms {
            self.counter = self.counter.wrapping_add(1) & 0x0FFF;
        } else {
            self.last_ms = ms;
            self.counter = 0;
        }
        let rand_b = self.next_u64();
        let mut bytes = [0u8; 16];
        bytes[0..6].copy_from_slice(&ms.to_be_bytes()[2..8]);
        bytes[6] = 0x70 | ((self.counter >> 8) as u8 & 0x0F);
        bytes[7] = (self.counter & 0xFF) as u8;
        bytes[8..16].copy_from_slice(&rand_b.to_be_bytes());
        bytes[8] = (bytes[8] & 0x3F) | 0x80;
        uuid::Uuid::from_bytes(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ids_are_v7_increasing_and_deterministic() {
        let mut a = IdGen::seeded(7);
        let mut b = IdGen::seeded(7);
        let mut last = uuid::Uuid::nil();
        for i in 0..100 {
            let u = a.next_uuid(1_000 + i / 10);
            assert_eq!(u.get_version_num(), 7);
            assert_eq!(u, b.next_uuid(1_000 + i / 10));
            assert!(u > last, "{u} not after {last}");
            last = u;
        }
        // a clock that goes backwards never produces a smaller id
        assert!(a.next_uuid(5) > last);
    }
}
