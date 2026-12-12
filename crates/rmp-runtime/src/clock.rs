//! Wall clock in unix milliseconds: the system clock, or a virtual one that follows tokio's paused time.

/// Unix milliseconds.
pub type Timestamp = u64;

/// 2026-01-01T00:00:00Z, where every `TestCore` clock starts.
pub const VIRTUAL_EPOCH_MS: Timestamp = 1_767_225_600_000;

#[derive(Clone, Debug)]
pub struct Clock {
    kind: Kind,
}

#[derive(Clone, Debug)]
enum Kind {
    System,
    /// `base + (tokio::time::Instant::now() - start)`. Under a paused tokio clock this moves only when tokio
    /// time moves (auto-advance or `advance`), so `cx.now()` and timers agree.
    Virtual {
        base: Timestamp,
        start: tokio::time::Instant,
    },
}

impl Clock {
    pub fn system() -> Self {
        Clock { kind: Kind::System }
    }

    /// A virtual clock starting at `base`. Must be created inside a tokio runtime context.
    pub fn virtual_at(base: Timestamp) -> Self {
        Clock {
            kind: Kind::Virtual {
                base,
                start: tokio::time::Instant::now(),
            },
        }
    }

    pub fn now(&self) -> Timestamp {
        match &self.kind {
            Kind::System => system_now_ms(),
            Kind::Virtual { base, start } => base + start.elapsed().as_millis() as u64,
        }
    }

    pub fn is_virtual(&self) -> bool {
        matches!(self.kind, Kind::Virtual { .. })
    }
}

pub(crate) fn system_now_ms() -> Timestamp {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// RFC 3339 UTC with millisecond precision, e.g. `2026-12-07T16:45:01.123Z`.
pub fn rfc3339(ms: Timestamp) -> String {
    let secs = (ms / 1000) as i64;
    let millis = ms % 1000;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

// Howard Hinnant's days-to-civil algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rfc3339_formats_epoch_and_virtual_start() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339(VIRTUAL_EPOCH_MS), "2026-01-01T00:00:00.000Z");
        assert_eq!(
            rfc3339(VIRTUAL_EPOCH_MS + 86_400_000 * 59 + 1),
            "2026-03-01T00:00:00.001Z"
        );
    }
}
