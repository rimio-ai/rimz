//! Lease graces and progress-driven query readiness.

use crate::lsp::registry::{Lease, State, StopReason};
use serde_json::Value;

pub(super) fn recycle_due(
    footprint: u64,
    ready_footprint: Option<u64>,
    policy: &super::HousekeepingPolicy,
    in_flight: usize,
    forwarding: usize,
    outstanding: bool,
) -> Option<u64> {
    if policy.recycle_factor == 0 || in_flight != 0 || forwarding != 0 || outstanding {
        return None;
    }
    let ceiling = ready_footprint?
        .saturating_mul(policy.recycle_factor)
        .max(policy.recycle_min_kb);
    (footprint > ceiling).then_some(ceiling)
}

pub(super) fn idle_expired(
    now: u64,
    ready_at: Option<u64>,
    last_request: Option<u64>,
    in_flight: usize,
    timeout: u64,
) -> bool {
    in_flight == 0
        && ready_at.is_some_and(|ready| {
            now.saturating_sub(ready.max(last_request.unwrap_or(ready))) >= timeout
        })
}

#[derive(Default)]
pub(super) struct Lifecycle {
    last_release: Option<u64>,
}

impl Lifecycle {
    pub(super) fn register(&mut self, leases: &mut Vec<Lease>, lease: Lease) {
        leases.retain(|old| old.launch_id != lease.launch_id || old.pid != lease.pid);
        leases.push(lease);
        self.last_release = None;
    }
    pub(super) fn retain(
        &mut self,
        leases: &mut Vec<Lease>,
        now: u64,
        keep: impl FnMut(&Lease) -> bool,
    ) {
        let had_leases = !leases.is_empty();
        leases.retain(keep);
        if had_leases && leases.is_empty() {
            self.last_release = Some(now);
        }
    }
    pub(super) fn expired(&self, leases: &[Lease], now: u64) -> Option<StopReason> {
        if !leases.is_empty() {
            return None;
        }
        match self.last_release {
            Some(released) if now.saturating_sub(released) >= 60_000 => Some(StopReason::Released),
            None if now >= 300_000 => Some(StopReason::NeverLeased),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Readiness {
    initialized_at: Option<u64>,
    open: Vec<Value>,
    ended: bool,
    last_progress_at: Option<u64>,
}

impl Readiness {
    pub(super) fn deadline(&self, now: u64) -> Option<u64> {
        if self.state(now) != State::Indexing || !self.open.is_empty() {
            return None;
        }
        match self.last_progress_at {
            None => self.initialized_at?.checked_add(10_000),
            Some(last) if self.ended => last.checked_add(2_000),
            Some(_) => None,
        }
    }

    pub(super) fn initialized(&mut self, now: u64) {
        self.initialized_at = Some(now);
    }
    pub(super) fn progress(&mut self, params: &Value, now: u64) {
        self.last_progress_at = Some(now);
        let token = &params["token"];
        match params["value"]["kind"].as_str() {
            Some("begin") if !self.open.contains(token) => self.open.push(token.clone()),
            Some("end") => {
                self.open.retain(|open| open != token);
                self.ended = true;
            }
            _ => {}
        }
    }
    pub(super) fn state(&self, now: u64) -> State {
        let Some(initialized) = self.initialized_at else {
            return State::Starting;
        };
        let settled = self.last_progress_at.map_or_else(
            || now.saturating_sub(initialized) >= 10_000,
            |last| self.ended && now.saturating_sub(last) >= 2_000,
        );
        if self.open.is_empty() && settled {
            State::Ready
        } else {
            State::Indexing
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recycling_requires_growth_past_the_ceiling_and_no_requests() {
        let policy = |recycle_factor, recycle_min_kb| super::super::HousekeepingPolicy {
            idle_timeout_ms: 0,
            recycle_factor,
            recycle_min_kb,
        };
        assert_eq!(
            recycle_due(201, Some(100), &policy(2, 0), 0, 0, false),
            Some(200)
        );
        assert_eq!(
            recycle_due(200, Some(100), &policy(2, 0), 0, 0, false),
            None
        );
        assert_eq!(
            recycle_due(201, Some(100), &policy(2, 300), 0, 0, false),
            None
        );
        assert_eq!(
            recycle_due(301, Some(100), &policy(2, 300), 0, 0, false),
            Some(300)
        );
        assert_eq!(
            recycle_due(301, Some(100), &policy(0, 0), 0, 0, false),
            None
        );
        assert_eq!(recycle_due(301, None, &policy(2, 0), 0, 0, false), None);
        assert_eq!(
            recycle_due(201, Some(100), &policy(2, 0), 1, 0, false),
            None
        );
        assert_eq!(recycle_due(201, Some(100), &policy(2, 0), 0, 0, true), None);
        assert_eq!(
            recycle_due(101, Some(100), &policy(1, 0), 0, 0, false),
            Some(100)
        );
        assert_eq!(
            recycle_due(u64::MAX, Some(u64::MAX), &policy(2, 0), 0, 0, false),
            None
        );
        assert_eq!(
            recycle_due(201, Some(100), &policy(2, 0), 0, 1, false),
            None
        );
    }

    #[test]
    fn readiness_deadline_is_the_next_time_only_transition() {
        let mut state = Readiness::default();
        assert_eq!(state.deadline(0), None);
        state.initialized(100);
        assert_eq!(state.deadline(100), Some(10_100));
        assert_eq!(state.state(10_099), State::Indexing);
        assert_eq!(state.state(10_100), State::Ready);
        assert_eq!(state.deadline(10_100), None);
        state.progress(&json!({"token":"a", "value":{"kind":"begin"}}), 200);
        assert_eq!(state.deadline(200), None);
        state.progress(&json!({"token":"a", "value":{"kind":"report"}}), 300);
        assert_eq!(state.deadline(300), None);
        state.progress(&json!({"token":"a", "value":{"kind":"end"}}), 400);
        assert_eq!(state.deadline(400), Some(2_400));
        assert_eq!(state.state(2_399), State::Indexing);
        assert_eq!(state.state(2_400), State::Ready);
        assert_eq!(state.deadline(2_400), None);
        state.progress(&json!({"token":"b", "value":{"kind":"begin"}}), 500);
        assert_eq!(state.deadline(500), None);
        let mut report_only = Readiness::default();
        report_only.initialized(100);
        report_only.progress(&json!({"token":"a", "value":{"kind":"report"}}), 200);
        assert_eq!(report_only.deadline(200), None);
    }

    #[test]
    fn idle_expiry_waits_for_readiness_and_in_flight_queries() {
        assert!(!idle_expired(20_000, None, None, 0, 2_000));
        assert!(!idle_expired(20_000, Some(10_000), None, 1, 2_000));
        assert!(!idle_expired(11_999, Some(10_000), Some(5_000), 0, 2_000));
        assert!(idle_expired(12_000, Some(10_000), Some(5_000), 0, 2_000));
        assert!(!idle_expired(16_999, Some(10_000), Some(15_000), 0, 2_000));
        assert!(idle_expired(17_000, Some(10_000), Some(15_000), 0, 2_000));
    }

    fn lease(pid: u32) -> Lease {
        Lease {
            launch_id: Some("launch".to_owned().into()),
            pid,
            start_token: "token".into(),
            since_ms: 0,
        }
    }

    #[test]
    fn anonymous_lease_keeps_broker_alive_until_release() {
        let lease = serde_json::from_value::<Lease>(
            json!({"pid": 1, "start_token": "token", "since_ms": 0}),
        );
        assert!(lease.is_ok(), "a launch id is an optional label");
        let mut state = Lifecycle::default();
        let mut leases = Vec::new();
        state.register(&mut leases, lease.unwrap());
        assert_eq!(state.expired(&leases, 600_000), None);
        state.retain(&mut leases, 600_000, |_| false);
        assert_eq!(state.expired(&leases, 660_000), Some(StopReason::Released));
    }

    #[test]
    fn leases_reap_release_and_cancel_restart_grace() {
        let mut state = Lifecycle::default();
        let mut leases = Vec::new();
        assert_eq!(state.expired(&leases, 299_999), None);
        assert_eq!(
            state.expired(&leases, 300_000),
            Some(StopReason::NeverLeased)
        );
        state.register(&mut leases, lease(1));
        state.register(&mut leases, lease(1));
        state.register(&mut leases, lease(2));
        assert_eq!(leases.len(), 2);
        state.retain(&mut leases, 400_000, |lease| lease.pid != 1);
        assert_eq!(leases.len(), 1);
        assert_eq!(state.expired(&leases, 500_000), None);
        state.retain(&mut leases, 500_000, |_| false);
        assert_eq!(state.expired(&leases, 559_999), None);
        state.register(&mut leases, lease(3));
        assert_eq!(state.expired(&leases, 560_000), None);
        state.retain(&mut leases, 600_000, |_| false);
        state.retain(&mut leases, 610_000, |_| false);
        assert_eq!(state.expired(&leases, 660_000), Some(StopReason::Released));
    }

    #[test]
    fn readiness_requires_initialized_and_all_progress_ended() {
        let mut state = Readiness::default();
        assert_eq!(state.state(50_000), State::Starting);
        state.initialized(100);
        assert_eq!(state.state(10_099), State::Indexing);
        assert_eq!(state.state(10_100), State::Ready);
        state.progress(&json!({"token": "a", "value": {"kind": "begin"}}), 200);
        state.progress(&json!({"token": "a", "value": {"kind": "end"}}), 300);
        assert_eq!(state.state(301), State::Indexing);
        state.progress(&json!({"token": 2, "value": {"kind": "begin"}}), 400);
        assert_eq!(state.state(30_000), State::Indexing);
        state.progress(&json!({"token": 2, "value": {"kind": "end"}}), 30_000);
        assert_eq!(state.state(31_999), State::Indexing);
        assert_eq!(state.state(32_000), State::Ready);
    }
}
