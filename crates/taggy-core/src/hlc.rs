use std::fmt;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::id::DeviceId;

/// Hybrid Logical Clock with fixed-width canonical string ordering:
/// `"{wall_ms:016}-{counter:08}-{device_id}"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hlc {
    pub wall_ms: u64,
    pub counter: u32,
    pub device_id: DeviceId,
}

impl Hlc {
    pub fn new(wall_ms: u64, counter: u32, device_id: DeviceId) -> Self {
        Self {
            wall_ms,
            counter,
            device_id,
        }
    }

    pub fn zero(device_id: DeviceId) -> Self {
        Self {
            wall_ms: 0,
            counter: 0,
            device_id,
        }
    }
}

impl fmt::Display for Hlc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:016}-{:08}-{}",
            self.wall_ms, self.counter, self.device_id
        )
    }
}

impl FromStr for Hlc {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut parts = s.splitn(3, '-');
        let wall_s = parts.next().ok_or_else(|| format!("invalid hlc: {s}"))?;
        let ctr_s = parts.next().ok_or_else(|| format!("invalid hlc: {s}"))?;
        let dev_s = parts.next().ok_or_else(|| format!("invalid hlc: {s}"))?;
        let wall_ms = wall_s
            .parse::<u64>()
            .map_err(|e| format!("invalid hlc wall_ms: {e}"))?;
        let counter = ctr_s
            .parse::<u32>()
            .map_err(|e| format!("invalid hlc counter: {e}"))?;
        let device_id = DeviceId::from_str(dev_s)
            .map_err(|e| format!("invalid hlc device_id: {e}"))?;
        Ok(Self {
            wall_ms,
            counter,
            device_id,
        })
    }
}

impl Serialize for Hlc {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Hlc {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Hlc::from_str(&s).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone)]
pub struct HlcClock {
    device_id: DeviceId,
    last_wall_ms: u64,
    counter: u32,
}

impl HlcClock {
    pub fn new(device_id: DeviceId) -> Self {
        Self {
            device_id,
            last_wall_ms: 0,
            counter: 0,
        }
    }

    pub fn device_id(&self) -> DeviceId {
        self.device_id
    }

    pub fn now(&mut self) -> Hlc {
        let phys = current_wall_ms();
        if phys > self.last_wall_ms {
            self.last_wall_ms = phys;
            self.counter = 0;
        } else {
            self.counter = self.counter.saturating_add(1);
        }
        Hlc::new(self.last_wall_ms, self.counter, self.device_id)
    }

    pub fn observe(&mut self, remote: &Hlc) {
        let phys = current_wall_ms();
        let max_wall = phys.max(self.last_wall_ms).max(remote.wall_ms);
        if max_wall == self.last_wall_ms && max_wall == remote.wall_ms {
            self.counter = self.counter.max(remote.counter).saturating_add(1);
        } else if max_wall == self.last_wall_ms {
            self.counter = self.counter.saturating_add(1);
        } else if max_wall == remote.wall_ms {
            self.last_wall_ms = max_wall;
            self.counter = remote.counter.saturating_add(1);
        } else {
            self.last_wall_ms = max_wall;
            self.counter = 0;
        }
    }
}

pub fn current_wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hlc_monotonic_and_string_order() {
        let dev = DeviceId::new_v4();
        let mut clock = HlcClock::new(dev);
        let a = clock.now();
        let b = clock.now();
        assert!(a < b);
        assert!(a.to_string() < b.to_string());

        let parsed: Hlc = b.to_string().parse().unwrap();
        assert_eq!(parsed, b);
    }

    #[test]
    fn hlc_observe_future_advances_clock() {
        let d1 = DeviceId::new_v4();
        let d2 = DeviceId::new_v4();
        let mut clock = HlcClock::new(d1);
        let future = Hlc::new(current_wall_ms() + 60_000, 5, d2);
        clock.observe(&future);
        let next = clock.now();
        assert!(next > future);
    }
}
