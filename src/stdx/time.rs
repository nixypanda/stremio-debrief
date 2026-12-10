use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(i64);

impl Timestamp {
    pub fn from_millis(millis: i64) -> Self {
        Self(millis)
    }

    pub fn millis(self) -> i64 {
        self.0
    }

    pub fn plus(self, d: Duration) -> Self {
        let millis = d.as_millis().min(i64::MAX as u128) as i64;
        Self(self.0.saturating_add(millis))
    }

    pub fn since(self, earlier: Self) -> Duration {
        let millis = self.0.saturating_sub(earlier.0).max(0) as u64;
        Duration::from_millis(millis)
    }
}

impl From<i64> for Timestamp {
    fn from(value: i64) -> Self {
        Self(value)
    }
}

impl From<Timestamp> for i64 {
    fn from(value: Timestamp) -> Self {
        value.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrphanDecision {
    Tracked,
    Observe,
    Wait,
    Reclaim,
}

pub fn orphan_decision(
    tracked: bool,
    access: Option<Timestamp>,
    at: Timestamp,
    idle: Duration,
) -> OrphanDecision {
    if tracked {
        return OrphanDecision::Tracked;
    }
    match access {
        None => OrphanDecision::Observe,
        Some(stamp) if at.since(stamp) > idle => OrphanDecision::Reclaim,
        Some(_) => OrphanDecision::Wait,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s_orphan_decision_table() {
        let at = Timestamp::from_millis(1_000_000);
        let idle = Duration::from_secs(60);
        let rows = [
            (true, None, OrphanDecision::Tracked),
            (false, None, OrphanDecision::Observe),
            (
                false,
                Some(Timestamp::from_millis(940_000)),
                OrphanDecision::Wait,
            ),
            (
                false,
                Some(Timestamp::from_millis(939_999)),
                OrphanDecision::Reclaim,
            ),
        ];
        for (tracked, access, expected) in rows {
            assert_eq!(orphan_decision(tracked, access, at, idle), expected);
        }
    }
}
