//! Debounced health of the refresh loop.

use jiff::Timestamp;

pub(super) use crate::sidebar::timing::HEALTH_ALERT_AFTER_FAILURES as ALERT_AFTER_FAILURES;
use crate::sidebar_pane::render::Alert;

/// Debounced health of the refresh loop. `failure_streak` counts consecutive
/// failed fetches so a lone blip never alarms; `alert` is active while the
/// loop is unhealthy and clears on recovery.
#[derive(Clone, Debug, Default)]
pub struct Health {
    pub failure_streak: u32,
    pub alert: Option<Alert>,
}

/// Fold the latest fetch outcome into the debounced refresh health.
///
/// - A failure bumps the streak and, once it crosses [`ALERT_AFTER_FAILURES`],
///   arms (or refreshes) an active alert, preserving `since` so "for Ns" grows
///   monotonically across an episode.
/// - A success resets the streak and clears any active alert.
pub(super) fn next_health(previous: &Health, failure: Option<String>, now: Timestamp) -> Health {
    match failure {
        Some(reason) => {
            let failure_streak = previous.failure_streak.saturating_add(1);
            let alert = if failure_streak >= ALERT_AFTER_FAILURES {
                let since = previous
                    .alert
                    .as_ref()
                    .map(|alert| alert.since)
                    .unwrap_or(now);
                Some(Alert::active(reason, since))
            } else {
                None
            };
            Health {
                failure_streak,
                alert,
            }
        }
        None => Health {
            failure_streak: 0,
            alert: None,
        },
    }
}
