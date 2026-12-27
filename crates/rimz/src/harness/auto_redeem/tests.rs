use super::*;
use crate::agents::{AgentRateLimits, RateLimitWindow, RedeemEffect};
use crate::ids::WorkspaceId;
use jiff::SignedDuration;

fn ts(seconds: i64) -> Timestamp {
    Timestamp::from_second(seconds).unwrap()
}

fn spent_capacity(now: Timestamp, gain: Duration) -> ProviderCapacity {
    ProviderCapacity::from_windows(vec![RateLimitWindow {
        used_percentage: Some(100),
        resets_at: Some(now + gain),
        duration_mins: Some(10_080),
        ..Default::default()
    }])
}

fn undated_spent_capacity() -> ProviderCapacity {
    ProviderCapacity::from_windows(vec![RateLimitWindow {
        used_percentage: Some(100),
        resets_at: None,
        duration_mins: Some(10_080),
        ..Default::default()
    }])
}

fn capacity_started_at(window_start: Timestamp, used_percentage: u8) -> ProviderCapacity {
    ProviderCapacity::from_windows(vec![RateLimitWindow {
        used_percentage: Some(used_percentage),
        resets_at: Some(window_start + Duration::from_secs(7 * 86_400)),
        duration_mins: Some(10_080),
        observed_at: Some(window_start),
        ..Default::default()
    }])
}

fn with_spent_five_hour(mut capacity: ProviderCapacity, now: Timestamp) -> ProviderCapacity {
    capacity.windows.push(RateLimitWindow {
        used_percentage: Some(100),
        resets_at: Some(now + Duration::from_secs(2 * 3_600)),
        duration_mins: Some(300),
        observed_at: Some(now),
        ..Default::default()
    });
    capacity
}

fn keeping_schedule(credits: ResetCredits) -> ResetCredits {
    ResetCredits {
        effect: RedeemEffect::KeepsSchedule,
        ..credits
    }
}

fn credits(now: Timestamp, expiry: Option<Duration>) -> ResetCredits {
    ResetCredits {
        count: 1,
        soonest_expiry: expiry.map(|duration| now + duration),
        expiries: Vec::new(),
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    }
}

fn verdict(
    capacity: Option<&ProviderCapacity>,
    credits: &ResetCredits,
    now: Timestamp,
) -> Option<RedeemReason> {
    redeem_verdict(
        capacity,
        credits,
        None,
        Duration::from_secs(12 * 3600),
        RedeemLevel::Paced,
        EXPIRY_RESCUE_LEAD,
        now,
    )
}

#[test]
fn verdict_covers_gain_hold_and_missing_data_matrix() {
    let now = ts(1_700_000_000);

    let blocked_one_day = spent_capacity(now, Duration::from_secs(24 * 3600));
    assert_eq!(
        verdict(
            Some(&blocked_one_day),
            &credits(now, Some(Duration::from_secs(25 * 3600))),
            now,
        ),
        Some(RedeemReason::BlockedGain),
        "a restarting window never redeems as doomed: the 24h gain alone pays"
    );

    let blocked_ten_minutes = spent_capacity(now, Duration::from_secs(10 * 60));
    assert_eq!(
        verdict(
            Some(&blocked_ten_minutes),
            &credits(now, Some(Duration::from_secs(7 * 86_400))),
            now,
        ),
        None,
    );

    let blocked_four_hours = spent_capacity(now, Duration::from_secs(4 * 3600));
    assert_eq!(
        verdict(
            Some(&blocked_four_hours),
            &credits(now, Some(Duration::from_secs(40 * 3600))),
            now,
        ),
        None,
        "4h gain plus 36h hold waits"
    );

    let blocked_three_days = spent_capacity(now, Duration::from_secs(3 * 86_400));
    assert_eq!(
        verdict(
            Some(&blocked_three_days),
            &credits(now, Some(Duration::from_secs(10 * 86_400))),
            now,
        ),
        Some(RedeemReason::BlockedGain),
    );

    let blocked_five_hours = spent_capacity(now, Duration::from_secs(5 * 3600));
    assert_eq!(
        verdict(
            Some(&blocked_five_hours),
            &credits(now, Some(Duration::from_secs(4 * 3600))),
            now,
        ),
        None,
        "a 5h-only block waits even when the credit dies first"
    );

    assert_eq!(
        verdict(None, &credits(now, Some(Duration::from_secs(30 * 60))), now,),
        Some(RedeemReason::ExpiryRescue),
    );
    assert_eq!(
        verdict(
            Some(&blocked_four_hours),
            &credits(now, Some(Duration::from_secs(20 * 60))),
            now,
        ),
        Some(RedeemReason::ExpiryRescue),
        "rescue wins over every limit reason"
    );
    assert_eq!(
        verdict(Some(&blocked_four_hours), &credits(now, None), now),
        None,
    );
    assert_eq!(
        verdict(Some(&undated_spent_capacity()), &credits(now, None), now),
        None,
        "a spent window without a future reset cannot redeem"
    );
    assert_eq!(
        verdict(
            None,
            &ResetCredits {
                count: 0,
                soonest_expiry: Some(now + Duration::from_secs(60)),
                expiries: Vec::new(),
                effect: crate::agents::RedeemEffect::RestartsWindow,
                grants: Vec::new(),
            },
            now,
        ),
        None,
    );
}

#[test]
fn limit_redemption_requires_opt_in_but_rescue_does_not() {
    let now = ts(1_700_000_000);
    let blocked = spent_capacity(now, Duration::from_secs(3 * 86_400));
    assert_eq!(
        redeem_verdict(
            Some(&blocked),
            &credits(now, None),
            None,
            Duration::from_secs(12 * 3600),
            RedeemLevel::Rescue,
            EXPIRY_RESCUE_LEAD,
            now,
        ),
        None,
    );
    let dying = credits(now, Some(Duration::from_secs(20 * 60)));
    for dying in [dying.clone(), keeping_schedule(dying)] {
        assert_eq!(
            redeem_verdict(
                None,
                &dying,
                None,
                Duration::from_secs(12 * 3600),
                RedeemLevel::Rescue,
                EXPIRY_RESCUE_LEAD,
                now,
            ),
            Some(RedeemReason::ExpiryRescue),
            "rescue needs neither the switch, a spent window, nor a paused agent ({:?})",
            dying.effect
        );
    }
}

#[test]
fn limit_redemption_needs_no_parked_agent() {
    let now = ts(1_700_000_000);
    let blocked = spent_capacity(now, Duration::from_secs(3 * 86_400));
    let restarting = credits(now, Some(Duration::from_secs(10 * 86_400)));
    for credits in [restarting.clone(), keeping_schedule(restarting)] {
        assert_eq!(
            redeem_verdict(
                Some(&blocked),
                &credits,
                None,
                Duration::from_secs(12 * 3600),
                RedeemLevel::Paced,
                EXPIRY_RESCUE_LEAD,
                now
            ),
            Some(RedeemReason::BlockedGain)
        );
    }
}

#[test]
fn a_kept_schedule_redeems_doomed_credits_and_never_schedules() {
    let now = ts(1_700_000_000);
    let hour = Duration::from_secs(3_600);
    let kept = |block: Duration, expiry: Duration| {
        verdict(
            Some(&spent_capacity(now, block)),
            &keeping_schedule(credits(now, Some(expiry))),
            now,
        )
    };
    assert_eq!(kept(24 * hour, 25 * hour), Some(RedeemReason::DoomedCredit));
    assert_eq!(kept(5 * hour, 4 * hour), Some(RedeemReason::DoomedCredit));
    assert_eq!(
        kept(3 * 24 * hour, 10 * 24 * hour),
        Some(RedeemReason::BlockedGain)
    );
    assert_eq!(kept(4 * hour, 40 * hour), None);

    let (capacity, chain) = due_chain(now);
    let schedule = |credits: &ResetCredits| {
        redeem_verdict(
            Some(&capacity),
            credits,
            Some(100.0),
            Duration::from_secs(12 * 3_600),
            RedeemLevel::Paced,
            EXPIRY_RESCUE_LEAD,
            now,
        )
    };
    assert_eq!(schedule(&chain), Some(RedeemReason::ScheduledRedeem));
    assert_eq!(schedule(&keeping_schedule(chain)), None);
}

fn due_chain(now: Timestamp) -> (ProviderCapacity, ResetCredits) {
    let expiry = now + Duration::from_secs(3 * 86_400);
    let capacity = ProviderCapacity::from_windows(vec![
        RateLimitWindow {
            used_percentage: Some(100),
            resets_at: Some(now + Duration::from_secs(4 * 3_600)),
            duration_mins: Some(300),
            observed_at: Some(now),
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(40),
            resets_at: Some(expiry),
            duration_mins: Some(10_080),
            observed_at: Some(now),
            ..Default::default()
        },
    ]);
    let chain = ResetCredits {
        count: 13,
        soonest_expiry: Some(expiry),
        expiries: vec![expiry; 13],
        effect: RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    };
    (capacity, chain)
}

#[test]
fn the_schedule_fires_only_behind_the_gate() {
    let now = ts(1_700_000_000);
    let (spent, chain) = due_chain(now);
    let mut unspent = spent.clone();
    unspent.windows[0].used_percentage = Some(40);
    let schedule = |capacity: &ProviderCapacity, level| {
        redeem_verdict(
            Some(capacity),
            &chain,
            Some(100.0),
            Duration::from_secs(12 * 3_600),
            level,
            EXPIRY_RESCUE_LEAD,
            now,
        )
    };
    assert_eq!(
        schedule(&unspent, RedeemLevel::Paced),
        None,
        "no spent window"
    );
    assert_eq!(schedule(&spent, RedeemLevel::Rescue), None, "rescue only");
    assert_eq!(
        schedule(&spent, RedeemLevel::Paced),
        Some(RedeemReason::ScheduledRedeem)
    );
}

#[test]
fn each_level_adds_its_reasons_to_the_one_below() {
    let now = ts(1_700_000_000);
    let hour = Duration::from_secs(3_600);
    let blocked = spent_capacity(now, 3 * 24 * hour);
    let (gate, chain) = due_chain(now);
    let cases = [
        (
            "rescue",
            None,
            credits(now, Some(Duration::from_secs(20 * 60))),
            Some(RedeemReason::ExpiryRescue),
        ),
        (
            "blocked",
            Some(blocked.clone()),
            credits(now, Some(10 * 24 * hour)),
            Some(RedeemReason::BlockedGain),
        ),
        (
            "doomed",
            Some(spent_capacity(now, 24 * hour)),
            keeping_schedule(credits(now, Some(25 * hour))),
            Some(RedeemReason::DoomedCredit),
        ),
        (
            "paced",
            Some(gate),
            chain,
            Some(RedeemReason::ScheduledRedeem),
        ),
    ];
    for (level, fires) in [
        (RedeemLevel::Rescue, &["rescue"][..]),
        (RedeemLevel::Gain, &["rescue", "blocked", "doomed"][..]),
        (
            RedeemLevel::Paced,
            &["rescue", "blocked", "doomed", "paced"][..],
        ),
    ] {
        for (name, capacity, credits, reason) in &cases {
            assert_eq!(
                redeem_verdict(
                    capacity.as_ref(),
                    credits,
                    Some(100.0),
                    Duration::from_secs(12 * 3_600),
                    level,
                    EXPIRY_RESCUE_LEAD,
                    now,
                ),
                reason.filter(|_| fires.contains(name)),
                "{name} at {level:?}"
            );
        }
    }
}

#[test]
fn rate_stamp_learns_growth_and_restarts_at_window_edges() {
    let observed = ts(1_700_000_000);
    let reset = observed + Duration::from_secs(7 * 86_400);
    let window = |used_percentage, resets_at, observed_at| RateLimitWindow {
        used_percentage: Some(used_percentage),
        resets_at: Some(resets_at),
        duration_mins: Some(10_080),
        observed_at: Some(observed_at),
        ..Default::default()
    };

    let first = update_rate_stamp(None, &window(10, reset, observed)).unwrap();
    assert_eq!(first.rate_pct_per_day, 0.0);

    let noisy = update_rate_stamp(
        Some(&first),
        &window(11, reset, observed + Duration::from_secs(5 * 60)),
    )
    .unwrap();
    assert_eq!(noisy, first, "a five-minute 1% tick is not a stable seed");

    let learned = update_rate_stamp(Some(&first), &window(15, reset, observed + T_MIN)).unwrap();
    assert_eq!(learned.rate_pct_per_day, 20.0);

    let folded = update_rate_stamp(
        Some(&learned),
        &window(25, reset, observed + T_MIN + Duration::from_secs(86_400)),
    )
    .unwrap();
    let alpha = 1.0 - 0.5_f64.powf(1.0 / 3.0);
    let expected = 20.0 + alpha * (10.0 - 20.0);
    assert!((folded.rate_pct_per_day - expected).abs() < 1e-9);

    let next_reset = reset + Duration::from_secs(86_400);
    let restarted = update_rate_stamp(
        Some(&folded),
        &window(
            1,
            next_reset,
            observed + T_MIN + Duration::from_secs(2 * 86_400),
        ),
    )
    .unwrap();
    assert_eq!(restarted.window_resets_at, next_reset);
    assert_eq!(restarted.last_used_pct, 1);
    assert_eq!(restarted.rate_pct_per_day, folded.rate_pct_per_day);

    let stale = update_rate_stamp(
        Some(&restarted),
        &window(
            90,
            next_reset,
            observed + T_MIN + Duration::from_secs(86_400),
        ),
    )
    .unwrap();
    assert_eq!(stale, restarted, "out-of-order observations are ignored");
}

#[test]
fn chain_deadlines_space_refills_and_fall_back_to_rescue() {
    let now = ts(1_700_000_000);
    let expiry = now + Duration::from_secs(20 * 86_400);
    let expiries = [expiry, expiry, expiry];
    let refill = Duration::from_secs(5 * 86_400);
    let rescue = expiry - EXPIRY_RESCUE_LEAD;

    assert_eq!(chain_deadline(&expiries[..1], Some(20.0)), Some(rescue));
    assert_eq!(
        chain_deadline(&expiries, Some(20.0)),
        Some(rescue - refill - refill)
    );
    assert_eq!(
        chain_deadline(&expiries, Some(RATE_FLOOR - 0.01)),
        Some(rescue)
    );

    let credits = ResetCredits {
        count: 3,
        soonest_expiry: Some(expiry),
        expiries: expiries.to_vec(),
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    };
    let deadline = rescue - refill - refill;
    let capacity = capacity_started_at(deadline - refill, 80);
    let early = deadline - Duration::from_secs(1);
    assert_eq!(
        redeem_verdict(
            Some(&with_spent_five_hour(capacity.clone(), early)),
            &credits,
            Some(20.0),
            Duration::from_secs(12 * 3_600),
            RedeemLevel::Paced,
            EXPIRY_RESCUE_LEAD,
            early,
        ),
        None,
    );
    assert_eq!(
        redeem_verdict(
            Some(&with_spent_five_hour(capacity, deadline)),
            &credits,
            Some(20.0),
            Duration::from_secs(12 * 3_600),
            RedeemLevel::Paced,
            EXPIRY_RESCUE_LEAD,
            deadline,
        ),
        Some(RedeemReason::ScheduledRedeem),
    );
}

#[test]
fn expired_credit_does_not_suppress_the_live_chain() {
    let now = ts(1_700_000_000);
    let expiry = now + Duration::from_secs(20 * 86_400);
    let credits = ResetCredits {
        count: 2,
        soonest_expiry: Some(now - Duration::from_secs(1)),
        expiries: vec![now - Duration::from_secs(1), expiry, expiry],
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    };
    let deadline = expiry - EXPIRY_RESCUE_LEAD - Duration::from_secs(5 * 86_400);
    let capacity = with_spent_five_hour(
        capacity_started_at(deadline - Duration::from_secs(5 * 86_400), 80),
        deadline,
    );

    assert_eq!(
        redeem_verdict(
            Some(&capacity),
            &credits,
            Some(20.0),
            Duration::from_secs(12 * 3_600),
            RedeemLevel::Paced,
            EXPIRY_RESCUE_LEAD,
            deadline,
        ),
        Some(RedeemReason::ScheduledRedeem),
    );
}

#[test]
fn window_start_paces_a_late_chain_after_every_reset() {
    let now = ts(1_700_000_000);
    let expiry = now + Duration::from_secs(36 * 3_600);
    let credits = ResetCredits {
        count: 3,
        soonest_expiry: Some(expiry),
        expiries: vec![expiry, expiry, expiry],
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    };
    let fresh = capacity_started_at(now, 0);

    assert!(chain_deadline(&credits.expiries, Some(100.0)).unwrap() < now);
    let later = now + Duration::from_secs(24 * 3_600);
    assert_eq!(
        redeem_verdict(
            Some(&with_spent_five_hour(fresh.clone(), now)),
            &credits,
            Some(100.0),
            Duration::from_secs(12 * 3_600),
            RedeemLevel::Paced,
            EXPIRY_RESCUE_LEAD,
            now,
        ),
        None,
        "a freshly zeroed window must not spend the next credit immediately"
    );
    assert_eq!(
        redeem_verdict(
            Some(&with_spent_five_hour(fresh, later)),
            &credits,
            Some(100.0),
            Duration::from_secs(12 * 3_600),
            RedeemLevel::Paced,
            EXPIRY_RESCUE_LEAD,
            later,
        ),
        Some(RedeemReason::ScheduledRedeem),
    );
}

#[test]
fn slow_burn_does_not_drain_an_overdue_chain_after_the_cooldown() {
    let now = ts(1_700_000_000);
    let expiry = now + Duration::from_secs(30 * 86_400);
    let credits = ResetCredits {
        count: 2,
        soonest_expiry: Some(expiry),
        expiries: vec![expiry, expiry],
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    };
    let fresh = with_spent_five_hour(capacity_started_at(now, 0), now + POST_SUCCESS_COOLDOWN);

    assert!(chain_deadline(&credits.expiries, Some(2.0)).unwrap() < now);
    assert_eq!(
        redeem_verdict(
            Some(&fresh),
            &credits,
            Some(2.0),
            Duration::from_secs(12 * 3_600),
            RedeemLevel::Paced,
            EXPIRY_RESCUE_LEAD,
            now + POST_SUCCESS_COOLDOWN,
        ),
        None,
    );
}

#[test]
fn scheduled_redeem_requires_a_dated_duration_window() {
    let now = ts(1_700_000_000);
    let expiry = now + Duration::from_secs(36 * 3_600);
    let credits = ResetCredits {
        count: 3,
        soonest_expiry: Some(expiry),
        expiries: vec![expiry, expiry, expiry],
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    };
    let missing_reset = ProviderCapacity::from_windows(vec![RateLimitWindow {
        used_percentage: Some(50),
        duration_mins: Some(10_080),
        ..Default::default()
    }]);
    let missing_duration = ProviderCapacity::from_windows(vec![RateLimitWindow {
        used_percentage: Some(50),
        resets_at: Some(now + Duration::from_secs(7 * 86_400)),
        ..Default::default()
    }]);

    for capacity in [missing_reset, missing_duration] {
        assert_eq!(
            redeem_verdict(
                Some(&with_spent_five_hour(capacity, now)),
                &credits,
                Some(100.0),
                Duration::from_secs(12 * 3_600),
                RedeemLevel::Paced,
                EXPIRY_RESCUE_LEAD,
                now,
            ),
            None,
        );
    }
}

#[test]
fn near_free_reset_defers_only_a_credit_that_comfortably_survives() {
    let now = ts(1_700_000_000);
    let reset = now + Duration::from_secs(60 * 60);
    let capacity = with_spent_five_hour(
        ProviderCapacity::from_windows(vec![RateLimitWindow {
            used_percentage: Some(20),
            resets_at: Some(reset),
            duration_mins: Some(10_080),
            observed_at: Some(now),
            ..Default::default()
        }]),
        now,
    );
    let chain = |expiry| ResetCredits {
        count: 3,
        soonest_expiry: Some(expiry),
        expiries: vec![expiry, expiry, expiry],
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    };

    assert_eq!(
        redeem_verdict(
            Some(&capacity),
            &chain(reset + MIN_HOLD),
            Some(100.0),
            Duration::from_secs(12 * 3_600),
            RedeemLevel::Paced,
            EXPIRY_RESCUE_LEAD,
            now,
        ),
        None,
        "a free refill wins while the credit retains a full hold interval"
    );
    assert_eq!(
        redeem_verdict(
            Some(&capacity),
            &chain(reset + MIN_HOLD - Duration::from_secs(1)),
            Some(100.0),
            Duration::from_secs(12 * 3_600),
            RedeemLevel::Paced,
            EXPIRY_RESCUE_LEAD,
            now,
        ),
        Some(RedeemReason::ScheduledRedeem),
        "a credit that cannot survive the reset keeps its chain deadline"
    );
}

#[test]
fn spent_reasons_and_opt_out_take_precedence_over_chain_scheduling() {
    let now = ts(1_700_000_000);
    let expiry = now + Duration::from_secs(3 * 86_400);
    let chain = ResetCredits {
        count: 13,
        soonest_expiry: Some(expiry),
        expiries: vec![expiry; 13],
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    };
    let blocked = spent_capacity(now, Duration::from_secs(2 * 86_400));

    assert_eq!(
        redeem_verdict(
            Some(&blocked),
            &chain,
            Some(100.0),
            Duration::from_secs(12 * 3_600),
            RedeemLevel::Paced,
            EXPIRY_RESCUE_LEAD,
            now,
        ),
        Some(RedeemReason::BlockedGain),
    );
    let doomed_expiry = now + Duration::from_secs(12 * 3_600);
    let doomed = ResetCredits {
        count: 3,
        soonest_expiry: Some(doomed_expiry),
        expiries: vec![doomed_expiry; 3],
        effect: RedeemEffect::KeepsSchedule,
        grants: Vec::new(),
    };
    let short_block = spent_capacity(now, Duration::from_secs(60 * 60));
    assert_eq!(
        redeem_verdict(
            Some(&short_block),
            &doomed,
            Some(100.0),
            Duration::from_secs(12 * 3_600),
            RedeemLevel::Paced,
            EXPIRY_RESCUE_LEAD,
            now,
        ),
        Some(RedeemReason::DoomedCredit),
    );
    assert_eq!(
        redeem_verdict(
            Some(&blocked),
            &chain,
            Some(100.0),
            Duration::from_secs(12 * 3_600),
            RedeemLevel::Rescue,
            EXPIRY_RESCUE_LEAD,
            now,
        ),
        None,
    );
}

#[test]
fn scheduled_reason_round_trips() {
    assert_eq!(RedeemReason::ScheduledRedeem.as_str(), "scheduled_redeem");
    assert_eq!(
        serde_json::from_str::<RedeemReason>("\"scheduled_redeem\"").unwrap(),
        RedeemReason::ScheduledRedeem
    );
}

#[test]
fn stamp_cooldowns_distinguish_attempts_and_successes() {
    let now = ts(1_700_000_000);
    let mut stamp = RedeemStamp {
        attempted_at: now,
        request_id: "request".to_owned(),
        reason: RedeemReason::BlockedGain,
        outcome: None,
    };
    assert!(!stamp_allows_attempt(
        Some(&stamp),
        now + Duration::from_secs(599)
    ));
    assert!(stamp_allows_attempt(Some(&stamp), now + ATTEMPT_COOLDOWN));

    stamp.outcome = Some("reset".to_owned());
    assert!(!stamp_allows_attempt(
        Some(&stamp),
        now + Duration::from_secs(1799)
    ));
    assert!(stamp_allows_attempt(
        Some(&stamp),
        now + POST_SUCCESS_COOLDOWN
    ));
    assert!(!stamp_allows_attempt(
        Some(&stamp),
        now - SignedDuration::from_secs(1)
    ));
}

#[test]
fn stamp_round_trips_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let path = runtime.shared_auto_redeem_path(&crate::ids::LoginKey::default_for(
        crate::ids::AgentKind::new_unchecked("codex"),
    ));
    let stamp = RedeemStamp {
        attempted_at: ts(1_700_000_000),
        request_id: "0195-request".to_owned(),
        reason: RedeemReason::DoomedCredit,
        outcome: Some("nothing_to_reset".to_owned()),
    };

    write_stamp(&path, &stamp).unwrap();

    assert_eq!(read_stamp(&path), Some(stamp));
}

fn manual_report() -> RedeemReport {
    RedeemReport {
        attempted_at: ts(1_700_000_000),
        reason: RedeemReason::Manual,
        credits: 1,
        soonest_expiry: None,
        natural_reset: None,
        outcome: None,
        windows_reset: false,
        window_resets: Vec::new(),
        before: None,
    }
}

#[test]
fn manual_consume_refuses_held_offers_before_locking_or_reserving() {
    use crate::agents::account::{ResetCreditAction, ResetCreditOffer};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct Action(Arc<AtomicUsize>);
    impl ResetCreditAction for Action {
        fn consume(self: Box<Self>, _: &str) -> Result<ResetCreditResult, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ResetCreditResult {
                outcome: RedemptionCode::Reset,
                windows_reset: 0,
                refreshed: None,
                refresh_error: None,
            })
        }
    }

    for code in [RedemptionCode::NoCredit, RedemptionCode::Cooldown] {
        let dir = tempfile::tempdir().unwrap();
        let runtime =
            RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        let key = LoginKey::default_for(crate::ids::AgentKind::new_unchecked("claude"));
        let consumed = Arc::new(AtomicUsize::new(0));
        let mut offer = ResetCreditOffer::new(
            None,
            credits(ts(1_700_000_000), None),
            None,
            Action(consumed.clone()),
        );
        let hold = RedeemHold {
            code,
            reason: "provider hold".to_owned(),
        };
        offer.hold = Some(hold.clone());
        let preview = ManualRedeem {
            credits: offer.credits.clone(),
            windows: Vec::new(),
            natural_reset: None,
            forecast: None,
            min_gain: Duration::ZERO,
            offer,
            stamp_at_read: None,
        };
        let result = preview.consume(&runtime, &key, uuid::Uuid::now_v7());
        assert!(matches!(result, Err(AutoRedeemErr::Held(actual)) if actual == hold));
        assert_eq!(consumed.load(Ordering::SeqCst), 0);
        assert!(!redeem_lock_path(&runtime, &key).exists());
        assert!(!runtime.shared_auto_redeem_path(&key).exists());
    }
}

#[test]
fn manual_tail_bypasses_cooldown_and_reserves_before_consuming() {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let key = LoginKey::default_for(crate::ids::AgentKind::new_unchecked(CODEX_KIND));
    let path = runtime.shared_auto_redeem_path(&key);
    let now = ts(1_700_000_000);
    let seen = RedeemStamp {
        attempted_at: now - SignedDuration::from_secs(60),
        request_id: "auto".to_owned(),
        reason: RedeemReason::BlockedGain,
        outcome: Some("reset".to_owned()),
    };
    write_stamp(&path, &seen).unwrap();
    let consumed = std::cell::Cell::new(false);
    let redeemed = consume_manual_redemption(
        &runtime,
        &key,
        RedeemReport {
            attempted_at: now,
            ..manual_report()
        },
        Some(&seen),
        "manual",
        || {
            let reservation = read_stamp(&path).unwrap();
            assert_eq!(reservation.reason, RedeemReason::Manual);
            assert_eq!(reservation.request_id, "manual");
            assert_eq!(reservation.outcome, None);
            consumed.set(true);
            Ok(ResetCreditResult {
                outcome: RedemptionCode::Reset,
                windows_reset: 2,
                refreshed: None,
                refresh_error: Some("refresh failed".to_owned()),
            })
        },
    );
    assert!(
        redeemed.is_ok(),
        "manual redemption must ignore the auto cooldown"
    );
    let redeemed = redeemed.unwrap();
    assert!(consumed.get());
    assert_eq!(redeemed.report.reason, RedeemReason::Manual);
    assert_eq!(redeemed.report.outcome, Some(RedemptionCode::Reset));
    assert!(redeemed.usage.is_none());
    assert_eq!(redeemed.refresh_error.as_deref(), Some("refresh failed"));
    let stamp = read_stamp(&path).unwrap();
    assert_eq!(stamp.reason, RedeemReason::Manual);
    assert_eq!(stamp.outcome.as_deref(), Some("reset"));
    assert!(!stamp_allows_attempt(Some(&stamp), now + ATTEMPT_COOLDOWN));
}

#[test]
fn manual_tail_refuses_newer_attempts_and_live_reservations() {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let key = LoginKey::default_for(crate::ids::AgentKind::new_unchecked(CODEX_KIND));
    let path = runtime.shared_auto_redeem_path(&key);
    let now = ts(1_700_000_000);
    let reservation = RedeemStamp {
        attempted_at: now - SignedDuration::from_secs(60),
        outcome: None,
        request_id: "auto".to_owned(),
        reason: RedeemReason::BlockedGain,
    };
    for (seen, attempted_at, outcome) in [
        (None, now + SignedDuration::from_secs(1), Some("reset")),
        (None, now - SignedDuration::from_secs(5), Some("reset")),
        (Some(&reservation), reservation.attempted_at, None),
    ] {
        let stamp = RedeemStamp {
            attempted_at,
            outcome: outcome.map(str::to_owned),
            request_id: "auto".to_owned(),
            reason: RedeemReason::BlockedGain,
        };
        write_stamp(&path, &stamp).unwrap();
        let result = consume_manual_redemption(
            &runtime,
            &key,
            RedeemReport {
                attempted_at: now + Duration::from_secs(2),
                ..manual_report()
            },
            seen,
            "manual",
            || panic!("a racing helper must prevent consuming"),
        );
        let error = result.err().expect("must refuse").to_string();
        assert!(
            error.contains("auto-redeem") && error.contains("rerun"),
            "{error}"
        );
        assert_eq!(read_stamp(&path), Some(stamp));
    }
}

#[test]
fn manual_failed_reservation_never_consumes_a_credit() {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let key = LoginKey::default_for(crate::ids::AgentKind::new_unchecked(CODEX_KIND));
    std::fs::create_dir_all(runtime.shared_auto_redeem_path(&key)).unwrap();
    let report = RedeemReport {
        attempted_at: ts(10),
        ..manual_report()
    };
    let result = consume_manual_redemption(&runtime, &key, report.clone(), None, "manual", || {
        panic!("a failed reservation must prevent consuming")
    });
    let error = result.err().expect("must fail");
    assert_eq!(error.attempted_report(), Some(&report));
    assert!(error.to_string().contains("stamp"));
}

#[test]
fn manual_stamp_reads_and_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stamp.json");
    std::fs::write(&path, br#"{"attempted_at":"2026-01-01T00:00:00Z","request_id":"manual","reason":"manual","outcome":"reset"}"#).unwrap();
    let stamp = read_stamp(&path).expect("manual stamp must parse");
    assert_eq!(stamp.reason, RedeemReason::Manual);
    write_stamp(&path, &stamp).unwrap();
    assert_eq!(read_stamp(&path), Some(stamp));
}

#[test]
fn a_request_round_trips_and_ignores_obsolete_evidence() {
    let request = AutoRedeemRequest {
        workspace_id: WorkspaceId::from_project_root(Path::new("/srv/project")),
        login: LoginKey::default_for(crate::ids::AgentKind::new_unchecked(CODEX_KIND)),
        reason: RedeemReason::BlockedGain,
        request_id: uuid::Uuid::now_v7(),
    };
    let mut payload = serde_json::to_value(&request).unwrap();
    assert_eq!(
        serde_json::from_value::<AutoRedeemRequest>(payload.clone()).unwrap(),
        request
    );
    assert_eq!(payload.as_object().unwrap().len(), 4);
    payload
        .as_object_mut()
        .unwrap()
        .insert("legacy_evidence".into(), true.into());
    assert_eq!(
        serde_json::from_value::<AutoRedeemRequest>(payload).unwrap(),
        request
    );
}

#[test]
fn producer_reserves_a_spawn_and_paces_the_next_tick() {
    let now = ts(1_700_000_000);
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let key: LoginKey = "codex@default".parse().unwrap();
    let mut cache = crate::agents::account::RateLimitsCache::default();
    cache
        .entries
        .insert(key.clone().into(), rate_limit_entry(&[(10_080, 100)], now));
    write_temp_then_rename_cache(
        &crate::agents::account::RateLimitsCache::shared_path(&runtime),
        &cache,
    )
    .unwrap();
    let mut panel = crate::sidebar::test_support::provider_panel(CODEX_KIND, Vec::new());
    panel.reset_credits = Some(credits(now, Some(Duration::from_secs(10 * 86_400))));
    seed_credit_entry(
        &runtime,
        &key,
        panel.reset_credits.clone().unwrap(),
        None,
        now,
    );
    let config = config_at(RedeemLevel::Paced);
    let stamp_path = runtime.shared_auto_redeem_path(&key);
    let mut spawned = 0;
    for tick in [now, now + Duration::from_secs(1)] {
        redeem_credits_with(
            std::slice::from_ref(&panel),
            &BTreeMap::new(),
            &runtime,
            &RoomLoginSet::native(),
            &config,
            tick,
            |_, _, _, _| {
                spawned += 1;
                true
            },
        );
        let stamp = read_stamp(&stamp_path).unwrap();
        assert_eq!(stamp.attempted_at, now);
        assert_eq!(stamp.reason, RedeemReason::BlockedGain);
        assert_eq!(stamp.outcome, None);
    }
    assert_eq!(spawned, 1, "the pending reservation paces producer ticks");
    assert_eq!(
        read_rate_stamp(&runtime.shared_auto_redeem_rate_path(&key)),
        Some(RateStamp {
            window_resets_at: now + Duration::from_secs(3 * 86_400),
            last_used_pct: 100,
            last_observed_at: now,
            rate_pct_per_day: 0.0,
        })
    );
}

#[test]
fn spawn_failure_cancels_only_its_matching_reservation() {
    let now = ts(1_700_000_000);
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let path = runtime.shared_auto_redeem_path(&crate::ids::LoginKey::default_for(
        crate::ids::AgentKind::new_unchecked(CODEX_KIND),
    ));

    assert!(reserve_attempt(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(CODEX_KIND)),
        RedeemReason::ExpiryRescue,
        now,
        "request-a"
    ));
    cancel_attempt_reservation(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(CODEX_KIND)),
        "request-b",
    );
    assert_eq!(read_stamp(&path).unwrap().request_id, "request-a");

    cancel_attempt_reservation(
        &runtime,
        &crate::ids::LoginKey::default_for(crate::ids::AgentKind::new_unchecked(CODEX_KIND)),
        "request-a",
    );
    assert!(read_stamp(&path).is_none());
}

fn rate_limit_entry(
    windows: &[(u32, u8)],
    now: Timestamp,
) -> crate::agents::account::RateLimitCacheEntry {
    crate::agents::account::RateLimitCacheEntry {
        limits: AgentRateLimits {
            windows: windows
                .iter()
                .map(|(duration_mins, used_percentage)| RateLimitWindow {
                    used_percentage: Some(*used_percentage),
                    resets_at: Some(now + Duration::from_secs(3 * 86_400)),
                    duration_mins: Some(*duration_mins),
                    observed_at: Some(now),
                    source: crate::agents::context::WindowSource::Authoritative,
                    ..Default::default()
                })
                .collect(),
        },
        ..Default::default()
    }
}

#[test]
fn an_idle_account_spawns_a_rescue_only_at_expiry_whatever_its_cached_windows_read() {
    let now = ts(1_700_000_000);
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let key = |name: &str| format!("codex@{name}").parse::<LoginKey>().unwrap();
    let default = LoginKey::default_for(crate::ids::AgentKind::new_unchecked(CODEX_KIND));
    let mut cache = crate::agents::account::RateLimitsCache::default();
    cache.entries.extend([
        (
            default.clone().into(),
            rate_limit_entry(&[(300, 0), (10_080, 0)], now),
        ),
        (
            key("used").into(),
            rate_limit_entry(&[(300, 0), (10_080, 40)], now),
        ),
        (key("spent").into(), rate_limit_entry(&[(10_080, 100)], now)),
        (
            key("unused").into(),
            rate_limit_entry(&[(300, 0), (10_080, 0)], now),
        ),
    ]);
    for (name, five_hour_reset) in [("fresh", 300 * 60), ("running", 2 * 3_600)] {
        let mut entry = rate_limit_entry(&[(300, 1), (10_080, 0)], now);
        entry.limits.windows[0].resets_at = Some(now + Duration::from_secs(five_hour_reset));
        cache.entries.insert(key(name).into(), entry);
    }
    write_temp_then_rename_cache(
        &crate::agents::account::RateLimitsCache::shared_path(&runtime),
        &cache,
    )
    .unwrap();
    let dying = credits(now, Some(Duration::from_secs(20 * 60)));
    let idle_credits = BTreeMap::from([
        (key("fresh"), dying.clone()),
        (key("running"), dying.clone()),
        (key("used"), dying.clone()),
        (
            key("spent"),
            credits(now, Some(Duration::from_secs(10 * 86_400))),
        ),
        (key("unused"), dying.clone()),
        (key("unknown"), dying.clone()),
    ]);
    let mut panel = crate::sidebar::test_support::provider_panel(CODEX_KIND, Vec::new());
    seed_credit_entry(&runtime, &default, dying.clone(), None, now);
    panel.reset_credits = Some(dying);
    let config = config_at(RedeemLevel::Paced);

    let mut spawned = Vec::new();
    redeem_credits_with(
        std::slice::from_ref(&panel),
        &idle_credits,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config,
        now,
        |_, key, reason, _| {
            spawned.push((key.to_string(), reason));
            true
        },
    );

    let rescue = |name: &str| (format!("codex@{name}"), RedeemReason::ExpiryRescue);
    assert_eq!(
        spawned,
        [
            rescue("default"),
            rescue("fresh"),
            rescue("running"),
            rescue("unknown"),
            rescue("unused"),
            rescue("used")
        ],
        "a dying credit spawns the helper whatever the cached windows read, since the \
         unused-window skip is the helper's on its fresh read; a spent window alone \
         redeems nothing"
    );
    assert!(read_stamp(&runtime.shared_auto_redeem_path(&key("unused"))).is_some());
    assert!(read_stamp(&runtime.shared_auto_redeem_path(&key("spent"))).is_none());
    assert!(read_rate_stamp(&runtime.shared_auto_redeem_rate_path(&default)).is_some());
    assert!(
        read_rate_stamp(&runtime.shared_auto_redeem_rate_path(&key("used"))).is_none(),
        "burn-rate sampling stays with in-use logins"
    );
}

#[test]
fn the_helper_judges_an_idle_login_as_rescue_only_whatever_the_request_carried() {
    let now = ts(1_700_000_000);
    let config = config_at(RedeemLevel::Paced);
    let blocked = spent_capacity(now, Duration::from_secs(3 * 86_400));
    let held = credits(now, Some(Duration::from_secs(10 * 86_400)));
    let dying = credits(now, Some(Duration::from_secs(20 * 60)));
    let fresh = |idle, capacity: Option<&ProviderCapacity>, credits: &ResetCredits| {
        fresh_verdict(
            idle,
            &fresh_facts(capacity, credits, None, None),
            &config,
            now,
        )
    };
    assert_eq!(
        fresh(false, Some(&blocked), &held),
        Some(RedeemReason::BlockedGain)
    );
    assert_eq!(fresh(true, Some(&blocked), &held), None);
    assert_eq!(
        fresh(true, Some(&blocked), &dying),
        Some(RedeemReason::ExpiryRescue)
    );
    assert_eq!(fresh(true, None, &dying), Some(RedeemReason::ExpiryRescue));
    let unused = capacity_started_at(now, 0);
    assert_eq!(fresh(true, Some(&unused), &dying), None);
    let five_hour = |used_percentage, reset_secs| RateLimitWindow {
        used_percentage: Some(used_percentage),
        resets_at: Some(now + Duration::from_secs(reset_secs)),
        duration_mins: Some(300),
        observed_at: Some(now),
        ..Default::default()
    };
    let mut not_started = unused.clone();
    not_started.windows.push(five_hour(1, 300 * 60));
    assert_eq!(fresh(true, Some(&not_started), &dying), None);
    let mut running = unused.clone();
    running.windows.push(five_hour(1, 2 * 3_600));
    assert_eq!(
        fresh(true, Some(&running), &dying),
        Some(RedeemReason::ExpiryRescue)
    );
    assert_eq!(
        fresh(false, Some(&unused), &dying),
        Some(RedeemReason::ExpiryRescue)
    );
}

#[test]
fn redeem_keeps_a_live_old_login_continues_idle_once_it_ends_and_cancels_an_undeclared_key() {
    let now = ts(1_700_000_000);
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let key: LoginKey = "codex@work".parse().unwrap();
    let accounts = toml::from_str("[codex.work]\nhome = '/srv/work'\n").unwrap();
    let catalog = crate::agents::LoginCatalog::from_config(&accounts).unwrap();
    let mut agent = crate::agents::AgentState::seed(
        key.kind.clone(),
        "root".into(),
        crate::agents::AgentStatus::Idle,
        now,
    );
    agent.login = Some(key.name.clone());
    let logins = crate::agents::RoomLoginSet::new(
        Some(Default::default()),
        Some(catalog),
        Default::default(),
    );
    assert!(reserve_attempt(
        &runtime,
        &key,
        RedeemReason::ExpiryRescue,
        now,
        "request"
    ));
    let in_use = logins.clone().with_agents(&[agent.clone()]);
    let (selected, idle) = redeem_login(&runtime, &key, "request", &in_use).unwrap();
    assert_eq!((selected.key(), idle), (key.clone(), false));
    assert!(idle_logins(&in_use).is_empty());
    let unreadable = crate::agents::RoomLoginSet::new(
        None,
        Some(crate::agents::LoginCatalog::from_config(&accounts).unwrap()),
        Default::default(),
    );
    assert_eq!(
        idle_logins(&unreadable)
            .iter()
            .map(|login| login.key().to_string())
            .collect::<Vec<_>>(),
        ["codex@default", "codex@work", "claude@default"]
    );
    let (_, idle) = redeem_login(&runtime, &key, "request", &unreadable).unwrap();
    assert!(idle);

    agent.ended_at = Some(now);
    let ended = logins.with_agents(&[agent]);
    assert_eq!(
        idle_logins(&ended)
            .iter()
            .map(|login| login.key())
            .collect::<Vec<_>>(),
        std::slice::from_ref(&key)
    );
    let (selected, idle) = redeem_login(&runtime, &key, "request", &ended)
        .expect("a declared login no longer in use continues as idle");
    assert_eq!((selected.key(), idle), (key.clone(), true));
    assert_eq!(
        ended.env(&selected).get("CODEX_HOME").map(String::as_str),
        Some("/srv/work")
    );
    assert!(read_stamp(&runtime.shared_auto_redeem_path(&key)).is_some());

    let gone: LoginKey = "codex@gone".parse().unwrap();
    assert!(reserve_attempt(
        &runtime,
        &gone,
        RedeemReason::ExpiryRescue,
        now,
        "request"
    ));
    assert!(redeem_login(&runtime, &gone, "request", &ended).is_none());
    assert!(read_stamp(&runtime.shared_auto_redeem_path(&gone)).is_none());
}

#[test]
fn attempted_errors_retain_the_redeem_decision_report() {
    let report = RedeemReport {
        attempted_at: ts(100),
        reason: RedeemReason::BlockedGain,
        credits: 2,
        soonest_expiry: Some(ts(300)),
        natural_reset: Some(ts(200)),
        outcome: None,
        windows_reset: false,
        window_resets: Vec::new(),
        before: None,
    };

    let error = attempted_error(&report, AutoRedeemErr::Provider("offline".to_owned()));
    assert_eq!(error.attempted_report(), Some(&report));
    assert!(error.to_string().contains("offline"));
}

#[test]
fn failed_reservation_never_consumes_a_credit() {
    let dir = tempfile::tempdir().unwrap();
    let invalid_stamp_path = dir.path().join("parent-is-a-file").join("stamp.json");
    std::fs::write(dir.path().join("parent-is-a-file"), b"occupied").unwrap();
    let report = RedeemReport {
        attempted_at: ts(1_700_000_000),
        reason: RedeemReason::BlockedGain,
        credits: 1,
        soonest_expiry: None,
        natural_reset: None,
        outcome: None,
        windows_reset: false,
        window_resets: Vec::new(),
        before: None,
    };
    let consumed = std::cell::Cell::new(false);

    let result = finish_redemption(
        &"codex@default".parse().unwrap(),
        &invalid_stamp_path,
        "request",
        report.clone(),
        RedeemReason::BlockedGain,
        || {
            consumed.set(true);
            unreachable!("a failed durable reservation must stop the consume request")
        },
    );
    let Err(error) = result else {
        panic!("reservation must fail")
    };

    assert!(!consumed.get());
    assert_eq!(error.attempted_report(), Some(&report));

    let stamp_path = dir.path().join("stamp.json");
    let Err(consume_error) = finish_redemption(
        &"codex@default".parse().unwrap(),
        &stamp_path,
        "request-consume",
        report.clone(),
        RedeemReason::BlockedGain,
        || Err("provider boom".to_owned()),
    ) else {
        panic!("failed consume must return an attempted error")
    };
    assert_eq!(consume_error.attempted_report(), Some(&report));
}

fn open_capacity(now: Timestamp, week_reset: Duration) -> ProviderCapacity {
    ProviderCapacity::from_windows(vec![
        RateLimitWindow {
            used_percentage: Some(40),
            resets_at: Some(now + Duration::from_secs(2 * 3_600)),
            duration_mins: Some(300),
            observed_at: Some(now),
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(40),
            resets_at: Some(now + week_reset),
            duration_mins: Some(10_080),
            observed_at: Some(now),
            ..Default::default()
        },
    ])
}

fn chain(expiry: Timestamp) -> ResetCredits {
    ResetCredits {
        count: 2,
        soonest_expiry: Some(expiry),
        expiries: vec![expiry, expiry + Duration::from_secs(86_400)],
        effect: crate::agents::RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    }
}

fn forecast(
    capacity: Option<&ProviderCapacity>,
    credits: &ResetCredits,
    rate_pct_per_day: Option<f64>,
    level: RedeemLevel,
    now: Timestamp,
) -> Option<RedeemForecast> {
    redeem_forecast(
        &fresh_facts(capacity, credits, None, rate_pct_per_day),
        &config_at(level),
        now,
    )
}

fn config_at(level: RedeemLevel) -> AutoRedeemConfig {
    AutoRedeemConfig {
        level,
        ..Default::default()
    }
}

#[test]
fn forecast_reads_manual_armed_and_holding_from_a_dry_longest_window() {
    let now = ts(1_700_000_000);
    let day = Duration::from_secs(86_400);
    let hour = Duration::from_secs(3_600);

    let far = open_capacity(now, 3 * day);
    let blocked = chain(now + 5 * day);
    assert_eq!(
        forecast(Some(&far), &blocked, None, RedeemLevel::Rescue, now),
        Some(RedeemForecast::Manual),
        "the rescue level stays manual even when a dry week would block the gain"
    );
    assert_eq!(
        forecast(Some(&far), &blocked, None, RedeemLevel::Paced, now),
        Some(RedeemForecast::Armed),
        "a dry week three days from reset redeems for the blocked gain"
    );

    let near = open_capacity(now, 7 * hour);
    assert_eq!(
        forecast(
            Some(&near),
            &chain(now + 19 * hour),
            None,
            RedeemLevel::Paced,
            now
        ),
        Some(RedeemForecast::Holding),
        "a restarting window holds a credit expiring 12h after a near reset"
    );
    let survivor = chain(now + 7 * hour + 3 * day);
    for rate in [None, Some(20.0)] {
        assert_eq!(
            forecast(Some(&near), &survivor, rate, RedeemLevel::Paced, now),
            Some(RedeemForecast::Holding),
            "a near reset and a surviving credit hold at rate {rate:?}"
        );
    }
    assert_eq!(
        forecast(
            Some(&near),
            &chain(now + Duration::from_secs(20 * 60)),
            None,
            RedeemLevel::Paced,
            now
        ),
        Some(RedeemForecast::Armed),
        "the expiry rescue fires under auto-redeem too"
    );
}

#[test]
fn forecast_without_a_known_reset_is_armed_and_without_credits_is_none() {
    let now = ts(1_700_000_000);
    let credit = chain(now + Duration::from_secs(3 * 86_400));
    assert_eq!(
        forecast(None, &credit, None, RedeemLevel::Paced, now),
        Some(RedeemForecast::Armed)
    );
    let unstarted = ProviderCapacity::from_windows(vec![RateLimitWindow {
        used_percentage: Some(0),
        resets_at: None,
        duration_mins: Some(10_080),
        ..Default::default()
    }]);
    assert_eq!(
        forecast(Some(&unstarted), &credit, None, RedeemLevel::Paced, now),
        Some(RedeemForecast::Armed)
    );
    let empty = ResetCredits {
        count: 0,
        ..credit.clone()
    };
    assert_eq!(forecast(None, &empty, None, RedeemLevel::Paced, now), None);
    assert_eq!(forecast(None, &empty, None, RedeemLevel::Rescue, now), None);
}

#[test]
fn holding_forecast_stays_firm_until_the_longest_reset() {
    let start = ts(1_700_000_000);
    let hour = Duration::from_secs(3_600);
    let day = Duration::from_secs(86_400);
    let open = (open_capacity(start, 7 * hour), start + 7 * hour);
    let spent_five_hour = (
        ProviderCapacity::from_windows(vec![
            RateLimitWindow {
                used_percentage: Some(100),
                resets_at: Some(start + 4 * hour),
                duration_mins: Some(300),
                observed_at: Some(start),
                ..Default::default()
            },
            RateLimitWindow {
                used_percentage: Some(40),
                resets_at: Some(start + 3 * hour),
                duration_mins: Some(10_080),
                observed_at: Some(start),
                ..Default::default()
            },
        ]),
        start + 3 * hour,
    );

    for (capacity, week_reset) in [open, spent_five_hour] {
        let credits = chain(week_reset + 3 * day);
        for rate in [None, Some(20.0)] {
            let mut now = start;
            while now < week_reset {
                assert_eq!(
                    forecast(Some(&capacity), &credits, rate, RedeemLevel::Paced, now),
                    Some(RedeemForecast::Holding),
                    "hold flipped at {now} (rate {rate:?})"
                );
                assert_eq!(
                    redeem_verdict(
                        Some(&capacity),
                        &credits,
                        rate,
                        Duration::from_secs(12 * 3_600),
                        RedeemLevel::Paced,
                        EXPIRY_RESCUE_LEAD,
                        now,
                    ),
                    None,
                    "the producer fired during a hold at {now} (rate {rate:?})"
                );
                now += Duration::from_secs(10 * 60);
            }
        }
    }
}

#[test]
fn projection_forecasts_every_redeeming_panel_with_credits() {
    let now = ts(1_700_000_000);
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let mut snapshot =
        SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), Vec::new(), now);
    let mut codex = crate::sidebar::test_support::provider_panel(CODEX_KIND, Vec::new());
    codex.reset_credits = Some(chain(now + Duration::from_secs(3 * 86_400)));
    let mut claude = crate::sidebar::test_support::provider_panel("claude", Vec::new());
    claude.reset_credits = Some(claude_credit(now, Duration::from_secs(5 * 86_400)));
    for panel in [&codex, &claude] {
        seed_credit_entry(
            &runtime,
            &panel.login_key(),
            panel.reset_credits.clone().unwrap(),
            None,
            now,
        );
    }
    snapshot.providers = vec![codex, claude];
    let logins = crate::agents::RoomLoginSet::native();
    let forecasts = |snapshot: &SidebarSnapshot| {
        snapshot
            .providers
            .iter()
            .map(|panel| panel.redeem_forecast)
            .collect::<Vec<_>>()
    };

    for level in [RedeemLevel::Gain, RedeemLevel::Paced] {
        project_redeem_forecasts(&mut snapshot, &runtime, &config_at(level), &logins);
        assert_eq!(
            forecasts(&snapshot),
            [Some(RedeemForecast::Armed), Some(RedeemForecast::Armed)],
            "{level:?}"
        );
    }

    let config = config_at(RedeemLevel::Rescue);
    project_redeem_forecasts(&mut snapshot, &runtime, &config, &logins);
    assert_eq!(
        forecasts(&snapshot),
        [Some(RedeemForecast::Manual), Some(RedeemForecast::Manual)]
    );

    snapshot.providers[0].reset_credits = None;
    project_redeem_forecasts(&mut snapshot, &runtime, &config, &logins);
    assert_eq!(forecasts(&snapshot), [None, Some(RedeemForecast::Manual)]);
}

fn claude_pair(now: Timestamp, unselected: Duration) -> ResetCredits {
    let selected = claude_credit(now, Duration::from_secs(30 * 86_400))
        .grants
        .remove(0);
    let expiring = crate::agents::ResetGrant {
        count: 1,
        expiry: Some(now + unselected),
        clears: selected.clears.clone(),
        usable_now: true,
        ..Default::default()
    };
    ResetCredits {
        count: 2,
        soonest_expiry: expiring.expiry,
        expiries: vec![now + unselected, selected.expiry.unwrap()],
        effect: RedeemEffect::KeepsSchedule,
        grants: vec![expiring, selected],
    }
}

#[test]
fn the_producer_rescues_a_claude_login_only_for_its_selected_grant() {
    let now = ts(1_700_000_000);
    let dying = Duration::from_secs(20 * 60);
    let default: LoginKey = "claude@default".parse().unwrap();
    let spare: LoginKey = "claude@spare".parse().unwrap();
    for (credits, rescued) in [
        (claude_credit(now, dying), true),
        (claude_pair(now, dying), false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let runtime =
            RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        seed_credit_entry(&runtime, &default, credits.clone(), None, now);
        let mut rates = crate::agents::account::RateLimitsCache::default();
        rates.entries.insert(
            default.clone().into(),
            rate_limit_entry(&[(10_080, 40)], now),
        );
        write_temp_then_rename_cache(
            &crate::agents::account::RateLimitsCache::shared_path(&runtime),
            &rates,
        )
        .unwrap();
        let mut panel = crate::sidebar::test_support::provider_panel("claude", Vec::new());
        panel.reset_credits = Some(credits.clone());
        let mut spawned = Vec::new();
        redeem_credits_with(
            &[panel],
            &BTreeMap::from([(spare.clone(), credits)]),
            &runtime,
            &RoomLoginSet::native(),
            &AutoRedeemConfig::default(),
            now,
            |_, key, reason, _| {
                spawned.push((key.clone(), reason));
                true
            },
        );
        let expected = if rescued {
            vec![
                (default.clone(), RedeemReason::ExpiryRescue),
                (spare.clone(), RedeemReason::ExpiryRescue),
            ]
        } else {
            Vec::new()
        };
        assert_eq!(spawned, expected, "selected grant dying: {rescued}");
        assert!(
            !runtime.shared_auto_redeem_rate_path(&default).exists(),
            "a provider that cannot pace samples no burn rate"
        );
        for key in [&default, &spare] {
            assert_eq!(
                runtime.shared_auto_redeem_path(key).exists(),
                rescued,
                "{key}"
            );
        }
    }
}

#[test]
fn the_automatic_claude_verdict_judges_only_the_selected_grant() {
    let now = ts(1_700_000_000);
    let day = Duration::from_secs(86_400);
    let dying = Duration::from_secs(20 * 60);
    let judge = |idle, level, capacity: &ProviderCapacity, credits: &ResetCredits| {
        fresh_verdict(
            idle,
            &facts_of("claude", Some(capacity), credits),
            &config_at(level),
            now,
        )
    };
    let blocked = spent_capacity(now, 4 * day);
    let ordinary = claude_credit(now, 30 * day);
    for level in [RedeemLevel::Gain, RedeemLevel::Paced] {
        assert_eq!(
            judge(false, level, &blocked, &ordinary),
            Some(RedeemReason::BlockedGain),
            "{level:?}"
        );
    }
    assert_eq!(judge(false, RedeemLevel::Rescue, &blocked, &ordinary), None);
    let fable = |expiry| {
        let mut credits = claude_credit(now, expiry);
        credits.grants[0].clears = vec![
            "five_hour".to_owned(),
            "seven_day_overage_included".to_owned(),
        ];
        credits
    };
    assert_eq!(
        judge(false, RedeemLevel::Paced, &blocked, &fable(30 * day)),
        None,
        "a grant that does not clear the spent week never redeems for gain"
    );
    let mut cooling = ordinary.clone();
    cooling.grants[0].cooldown_until = Some(now + Duration::from_secs(600));
    let mut unselected = ordinary.clone();
    unselected.grants[0].selected = false;
    for refused in [cooling, unselected] {
        assert_eq!(judge(false, RedeemLevel::Gain, &blocked, &refused), None);
    }

    let in_use = week_at(now, 40);
    for idle in [false, true] {
        assert_eq!(
            judge(
                idle,
                RedeemLevel::Rescue,
                &in_use,
                &claude_credit(now, dying)
            ),
            Some(RedeemReason::ExpiryRescue),
            "idle: {idle}"
        );
        assert_eq!(
            judge(idle, RedeemLevel::Rescue, &in_use, &fable(dying)),
            Some(RedeemReason::ExpiryRescue),
            "a grant clearing only the 5h is still rescued, idle: {idle}"
        );
        assert_eq!(
            judge(idle, RedeemLevel::Paced, &in_use, &claude_pair(now, dying)),
            None,
            "another grant's expiry never rescues, idle: {idle}"
        );
    }

    let doomed_week = spent_capacity(now, day);
    let doomed = Duration::from_secs(36 * 3_600);
    assert_eq!(
        judge(
            false,
            RedeemLevel::Gain,
            &doomed_week,
            &claude_credit(now, doomed)
        ),
        Some(RedeemReason::DoomedCredit)
    );
    assert_eq!(
        judge(
            false,
            RedeemLevel::Gain,
            &doomed_week,
            &claude_pair(now, doomed)
        ),
        None,
        "another grant's doom is no reason to spend the selected one"
    );

    let mut five_hour_spent = week_at(now, 40);
    five_hour_spent.windows[0].used_percentage = Some(100);
    let mut low_gain = config_at(RedeemLevel::Gain);
    low_gain.min_gain = "1h".to_owned();
    for (config, expiry) in [
        (config_at(RedeemLevel::Gain), 6 * 3_600),
        (config_at(RedeemLevel::Paced), 6 * 3_600),
        (low_gain.clone(), 6 * 3_600),
        (low_gain, 30 * 86_400),
    ] {
        assert_eq!(
            fresh_verdict(
                false,
                &facts_of(
                    "claude",
                    Some(&five_hour_spent),
                    &fable(Duration::from_secs(expiry))
                ),
                &config,
                now
            ),
            None,
            "a grant that does not clear the week is rescue-only: {config:?}, expiry {expiry}s"
        );
    }
}

#[test]
fn a_claude_forecast_is_armed_only_on_a_claimable_grant_that_clears_the_longest_window() {
    let now = ts(1_700_000_000);
    let config = config_at(RedeemLevel::Gain);
    let forecast_of = |capacity: Option<&ProviderCapacity>, credits: &ResetCredits| {
        redeem_forecast(&facts_of("claude", capacity, credits), &config, now)
    };
    let open = week_at(now, 40);
    let ordinary = claude_credit(now, Duration::from_secs(5 * 86_400));
    for capacity in [Some(&open), None] {
        assert_eq!(
            forecast_of(capacity, &ordinary),
            Some(RedeemForecast::Armed)
        );
    }
    let mut five_hour_only = claude_credit(now, Duration::from_secs(20 * 60));
    five_hour_only.grants[0].clears = vec!["five_hour".to_owned()];
    assert_eq!(
        forecast_of(Some(&open), &five_hour_only),
        Some(RedeemForecast::Holding),
        "a rescue that leaves the week spent is no reset"
    );
    let mut cooling = ordinary.clone();
    cooling.grants[0].cooldown_until = Some(now + Duration::from_secs(600));
    let mut unselected = ordinary.clone();
    unselected.grants[0].selected = false;
    let undated = undated_spent_capacity();
    for refused in [&cooling, &unselected] {
        for capacity in [None, Some(&undated)] {
            assert_eq!(
                forecast_of(capacity, refused),
                Some(RedeemForecast::Holding),
                "no claimable grant, capacity known: {}",
                capacity.is_some()
            );
        }
    }
}

#[test]
fn the_assist_report_records_the_expiry_the_verdict_judged() {
    let now = ts(1_700_000_000);
    let pair = claude_pair(now, Duration::from_secs(5 * 60));
    assert_eq!(
        redemption_report(
            now,
            RedeemReason::ExpiryRescue,
            &AgentKind::new_unchecked("claude"),
            &pair,
            None,
            None
        )
        .soonest_expiry,
        pair.grants[1].expiry,
        "Claude's report carries its selected grant's own expiry"
    );
    let pooled = credits(now, Some(Duration::from_secs(600)));
    assert_eq!(
        redemption_report(
            now,
            RedeemReason::ExpiryRescue,
            &AgentKind::new_unchecked(CODEX_KIND),
            &pooled,
            None,
            None
        )
        .soonest_expiry,
        pooled.soonest_expiry
    );
}

#[test]
fn a_held_offer_leaves_the_pending_stamp_that_throttles_the_next_spawn() {
    let now = ts(1_700_000_000);
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let key: LoginKey = "claude@default".parse().unwrap();
    let credits = claude_credit(now, Duration::from_secs(20 * 60));
    seed_credit_entry(&runtime, &key, credits.clone(), None, now);
    let mut panel = crate::sidebar::test_support::provider_panel("claude", Vec::new());
    panel.reset_credits = Some(credits);
    let mut spawned = 0;
    for tick in [now, now + Duration::from_secs(3 * 60)] {
        redeem_credits_with(
            std::slice::from_ref(&panel),
            &BTreeMap::new(),
            &runtime,
            &RoomLoginSet::native(),
            &AutoRedeemConfig::default(),
            tick,
            |_, _, _, _| {
                spawned += 1;
                true
            },
        );
    }
    assert_eq!(spawned, 1, "the cached credit still reads claimable");
}

#[test]
fn after_an_ambiguous_claude_claim_the_stamp_blocks_and_a_refilled_window_declines() {
    let now = ts(1_700_000_000);
    let pending = RedeemStamp {
        attempted_at: now,
        request_id: "lost".to_owned(),
        reason: RedeemReason::BlockedGain,
        outcome: None,
    };
    assert!(!stamp_allows_attempt(
        Some(&pending),
        now + Duration::from_secs(9 * 60)
    ));
    let later = now + Duration::from_secs(11 * 60);
    assert!(stamp_allows_attempt(Some(&pending), later));
    let credits = claude_credit(now, Duration::from_secs(30 * 86_400));
    let config = config_at(RedeemLevel::Gain);
    let spent = spent_capacity(later, Duration::from_secs(4 * 86_400));
    assert_eq!(
        fresh_verdict(
            false,
            &facts_of("claude", Some(&spent), &credits),
            &config,
            later
        ),
        Some(RedeemReason::BlockedGain),
        "a claim that did not land leaves the week spent"
    );
    assert_eq!(
        fresh_verdict(
            false,
            &facts_of("claude", Some(&week_at(later, 0)), &credits),
            &config,
            later
        ),
        None,
        "a claim that landed refilled the week"
    );
}

fn seed_credit_entry(
    runtime: &RuntimePaths,
    key: &LoginKey,
    reset_credits: ResetCredits,
    extra_credits: Option<crate::agents::ExtraCredits>,
    now: Timestamp,
) {
    let path = runtime.shared_credits_path();
    let mut cache = crate::agents::credits::read_credits_cache(&path);
    cache.logins.insert(
        key.clone(),
        crate::agents::credits::ProviderCreditsEntry {
            ok: true,
            observed_at_ms: now.as_millisecond() as u64,
            reset_credits: Some(reset_credits),
            extra_credits,
            ..Default::default()
        },
    );
    write_temp_then_rename_cache(&path, &cache).unwrap();
}

#[test]
fn producer_follows_the_spend_step_without_a_parked_agent() {
    use crate::config::SpendOrder;
    let now = ts(1_700_000_000);
    for (order, extra, enabled, used, dying, expected) in [
        (
            SpendOrder::CreditsFirst,
            false,
            true,
            100,
            false,
            Some(RedeemReason::BlockedGain),
        ),
        (SpendOrder::CreditsFirst, true, true, 100, false, None),
        (
            SpendOrder::ResetsFirst,
            true,
            true,
            100,
            false,
            Some(RedeemReason::BlockedGain),
        ),
        (SpendOrder::CreditsFirst, false, false, 100, false, None),
        (
            SpendOrder::CreditsFirst,
            true,
            false,
            40,
            true,
            Some(RedeemReason::ExpiryRescue),
        ),
        (
            SpendOrder::CreditsFirst,
            true,
            true,
            40,
            true,
            Some(RedeemReason::ExpiryRescue),
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let runtime =
            RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        runtime.ensure_dirs().unwrap();
        let key: LoginKey = "codex@default".parse().unwrap();
        let mut rates = crate::agents::account::RateLimitsCache::default();
        rates
            .entries
            .insert(key.clone().into(), rate_limit_entry(&[(10_080, used)], now));
        write_temp_then_rename_cache(
            &crate::agents::account::RateLimitsCache::shared_path(&runtime),
            &rates,
        )
        .unwrap();
        let credits = credits(now, dying.then_some(Duration::from_secs(20 * 60)));
        seed_credit_entry(
            &runtime,
            &key,
            credits.clone(),
            extra.then(|| crate::agents::ExtraCredits::known(None, Some(100.0), None)),
            now,
        );
        let mut panel = crate::sidebar::test_support::provider_panel(CODEX_KIND, Vec::new());
        panel.reset_credits = Some(credits);
        let mut config = config_at(if enabled {
            RedeemLevel::Paced
        } else {
            RedeemLevel::Rescue
        });
        config.spend_order = order;
        let mut spawned = Vec::new();
        redeem_credits_with(
            &[panel],
            &BTreeMap::new(),
            &runtime,
            &RoomLoginSet::native(),
            &config,
            now,
            |_, _, reason, _| {
                spawned.push(reason);
                true
            },
        );
        assert_eq!(
            spawned,
            expected.into_iter().collect::<Vec<_>>(),
            "order {order:?}, extra {extra}, enabled {enabled}, used {used}, dying {dying}"
        );
    }
}

fn fresh_facts(
    capacity: Option<&ProviderCapacity>,
    credits: &ResetCredits,
    extra: Option<crate::agents::ExtraCredits>,
    rate: Option<f64>,
) -> SpendFacts {
    struct NeverConsume;
    impl crate::agents::account::ResetCreditAction for NeverConsume {
        fn consume(self: Box<Self>, _: &str) -> Result<ResetCreditResult, String> {
            panic!("a pure policy test never consumes a credit")
        }
    }
    let offer = crate::agents::account::ResetCreditOffer::new(
        capacity.cloned(),
        credits.clone(),
        extra,
        NeverConsume,
    );
    SpendFacts::from_offer(&"codex@default".parse().unwrap(), &offer, rate)
}

#[test]
fn fresh_paid_credit_prevents_a_consume_but_not_idle_expiry_rescue() {
    let now = ts(1_700_000_000);
    let capacity = spent_capacity(now, Duration::from_secs(3 * 86_400));
    let extra = Some(crate::agents::ExtraCredits::known(None, Some(100.0), None));
    let config = config_at(RedeemLevel::Paced);
    let facts = fresh_facts(Some(&capacity), &credits(now, None), extra.clone(), None);
    assert_eq!(fresh_verdict(false, &facts, &config, now), None);
    let dying = fresh_facts(
        Some(&capacity),
        &credits(now, Some(Duration::from_secs(20 * 60))),
        extra,
        None,
    );
    assert_eq!(
        fresh_verdict(true, &dying, &config, now),
        Some(RedeemReason::ExpiryRescue)
    );
    assert_eq!(
        fresh_verdict(false, &dying, &config, now),
        Some(RedeemReason::ExpiryRescue)
    );
}

#[test]
fn forecast_holds_while_paid_credit_precedes_resets() {
    let now = ts(1_700_000_000);
    let capacity = open_capacity(now, Duration::from_secs(3 * 86_400));
    let facts = fresh_facts(
        Some(&capacity),
        &credits(now, None),
        Some(crate::agents::ExtraCredits::known(None, Some(100.0), None)),
        None,
    );
    let mut config = config_at(RedeemLevel::Paced);
    assert_eq!(
        redeem_forecast(&facts, &config, now),
        Some(RedeemForecast::Holding)
    );
    config.spend_order = crate::config::SpendOrder::ResetsFirst;
    assert_eq!(
        redeem_forecast(&facts, &config, now),
        Some(RedeemForecast::Armed)
    );

    let untimed = ProviderCapacity::from_windows(vec![RateLimitWindow {
        used_percentage: Some(40),
        resets_at: None,
        duration_mins: Some(10_080),
        observed_at: Some(now),
        ..Default::default()
    }]);
    let untimed_facts = fresh_facts(
        Some(&untimed),
        &credits(now, None),
        Some(crate::agents::ExtraCredits::known(None, Some(100.0), None)),
        None,
    );
    let untimed_without_paid = fresh_facts(Some(&untimed), &credits(now, None), None, None);
    config.spend_order = crate::config::SpendOrder::CreditsFirst;
    assert_eq!(
        redeem_forecast(&untimed_facts, &config, now),
        Some(RedeemForecast::Holding)
    );
    assert_eq!(
        redeem_forecast(&untimed_without_paid, &config, now),
        Some(RedeemForecast::Armed)
    );
}

#[test]
fn shared_provider_account_identity_selects_one_redeem_lock() {
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let first: LoginKey = "codex@default".parse().unwrap();
    let second: LoginKey = "codex@work".parse().unwrap();
    let unknown: LoginKey = "codex@unknown".parse().unwrap();
    let mut cache = crate::agents::credits::CreditsCache::default();
    for key in [&first, &second] {
        cache.logins.insert(
            key.clone(),
            crate::agents::credits::ProviderCreditsEntry {
                account_key: Some("provider/account".into()),
                ..Default::default()
            },
        );
    }
    write_temp_then_rename_cache(&runtime.shared_credits_path(), &cache).unwrap();
    assert_eq!(
        redeem_lock_path(&runtime, &first),
        redeem_lock_path(&runtime, &second)
    );
    assert_ne!(
        redeem_lock_path(&runtime, &first),
        redeem_lock_path(&runtime, &unknown)
    );
    assert!(redeem_lock_path(&runtime, &unknown).ends_with("auto_redeem.codex@unknown.lock"));
}

fn facts_of(kind: &str, capacity: Option<&ProviderCapacity>, credits: &ResetCredits) -> SpendFacts {
    let mut facts = fresh_facts(capacity, credits, None, None);
    if kind != CODEX_KIND {
        facts = SpendFacts::from_offer(
            &format!("{kind}@default").parse().unwrap(),
            &crate::agents::account::ResetCreditOffer::new(
                capacity.cloned(),
                credits.clone(),
                None,
                NoConsume,
            ),
            None,
        );
    }
    facts
}

struct NoConsume;

impl crate::agents::account::ResetCreditAction for NoConsume {
    fn consume(self: Box<Self>, _: &str) -> Result<ResetCreditResult, String> {
        panic!("a marker forecast never consumes a credit")
    }
}

fn week_at(now: Timestamp, week_used: u8) -> ProviderCapacity {
    let mut capacity = open_capacity(now, Duration::from_secs(3 * 86_400));
    capacity.windows[1].used_percentage = Some(week_used);
    capacity
}

fn claude_credit(now: Timestamp, expiry: Duration) -> ResetCredits {
    let at = now + expiry;
    ResetCredits {
        count: 1,
        soonest_expiry: Some(at),
        expiries: vec![at],
        effect: RedeemEffect::KeepsSchedule,
        grants: vec![crate::agents::ResetGrant {
            count: 1,
            expiry: Some(at),
            clears: vec!["five_hour".to_owned(), "seven_day".to_owned()],
            selected: true,
            usable_now: true,
            ..Default::default()
        }],
    }
}

fn marker(kind: &str, capacity: &ProviderCapacity, credits: &ResetCredits) -> RedeemForecast {
    let now = ts(1_700_000_000);
    marker_forecast(
        &facts_of(kind, Some(capacity), credits),
        &AutoRedeemConfig::default(),
        false,
        now,
    )
    .unwrap()
}

#[test]
fn the_marker_on_a_kind_rimz_redeems_is_its_forecast() {
    let now = ts(1_700_000_000);
    let config = config_at(RedeemLevel::Paced);
    let far = open_capacity(now, Duration::from_secs(3 * 86_400));
    let near = open_capacity(now, Duration::from_secs(7 * 3_600));
    let hour = Duration::from_secs(3_600);
    let five_days = Duration::from_secs(5 * 86_400);
    for (kind, capacity, credits, expected) in [
        (
            CODEX_KIND,
            &far,
            chain(now + five_days),
            RedeemForecast::Armed,
        ),
        (
            CODEX_KIND,
            &near,
            chain(now + 19 * hour),
            RedeemForecast::Holding,
        ),
        (
            "claude",
            &far,
            claude_credit(now, five_days),
            RedeemForecast::Armed,
        ),
        (
            "claude",
            &near,
            claude_credit(now, five_days),
            RedeemForecast::Holding,
        ),
    ] {
        for limit_stopped in [false, true] {
            assert_eq!(
                marker_forecast(
                    &facts_of(kind, Some(capacity), &credits),
                    &config,
                    limit_stopped,
                    now
                ),
                Some(expected),
                "{kind}, limit stopped: {limit_stopped}"
            );
        }
    }
}

#[test]
fn the_users_marker_rests_then_lights_soon_and_now() {
    let now = ts(1_700_000_000);
    let day = Duration::from_secs(86_400);
    let codex = chain(now + 5 * day);
    let claude = claude_credit(now, 5 * day);
    for (kind, credits) in [(CODEX_KIND, &codex), ("claude", &claude)] {
        assert_eq!(
            marker(kind, &week_at(now, 40), credits),
            RedeemForecast::Manual,
            "{kind} at rest"
        );
        assert_eq!(
            marker(kind, &week_at(now, 89), credits),
            RedeemForecast::Manual,
            "{kind} with 11% left"
        );
        assert_eq!(
            marker(kind, &week_at(now, 95), credits),
            RedeemForecast::Soon,
            "{kind} under 10% left"
        );
        assert_eq!(
            marker(kind, &week_at(now, 100), credits),
            RedeemForecast::Now,
            "{kind} on a dry week"
        );
    }
    let mut near_reset = week_at(now, 100);
    near_reset.windows[1].resets_at = Some(now + Duration::from_secs(2 * 3_600));
    assert_eq!(
        marker("claude", &near_reset, &claude_credit(now, 5 * day)),
        RedeemForecast::Manual,
        "a dry week resetting within the minimum gain is not worth a credit"
    );
}

#[test]
fn the_users_marker_lights_now_within_a_day_of_expiry_unless_the_window_is_unused() {
    let now = ts(1_700_000_000);
    let hour = Duration::from_secs(3_600);
    let unused = ProviderCapacity::from_windows(vec![
        RateLimitWindow {
            used_percentage: Some(0),
            resets_at: Some(now + 5 * hour),
            duration_mins: Some(300),
            observed_at: Some(now),
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(0),
            resets_at: Some(now + 7 * 24 * hour),
            duration_mins: Some(10_080),
            observed_at: Some(now),
            ..Default::default()
        },
    ]);
    let codex = |expiry| ResetCredits {
        count: 1,
        soonest_expiry: Some(now + expiry),
        expiries: vec![now + expiry],
        effect: RedeemEffect::RestartsWindow,
        grants: Vec::new(),
    };
    for (kind, credits) in [
        (CODEX_KIND, codex(12 * hour)),
        ("claude", claude_credit(now, 12 * hour)),
    ] {
        assert_eq!(
            marker(kind, &week_at(now, 40), &credits),
            RedeemForecast::Now,
            "{kind} expiring in 12h"
        );
        assert_eq!(
            marker(kind, &unused, &credits),
            RedeemForecast::Manual,
            "{kind} on an unused window"
        );
    }
    let observed = now - Duration::from_secs(10 * 60);
    let aged_unstarted = ProviderCapacity::from_windows(vec![
        RateLimitWindow {
            used_percentage: Some(1),
            resets_at: Some(observed + 5 * hour),
            duration_mins: Some(300),
            observed_at: Some(observed),
            ..Default::default()
        },
        RateLimitWindow {
            used_percentage: Some(1),
            resets_at: Some(observed + 7 * 24 * hour),
            duration_mins: Some(10_080),
            observed_at: Some(observed),
            ..Default::default()
        },
    ]);
    for (kind, credits) in [
        (CODEX_KIND, codex(12 * hour)),
        ("claude", claude_credit(now, 12 * hour)),
    ] {
        assert_eq!(
            marker(kind, &aged_unstarted, &credits),
            RedeemForecast::Manual,
            "{kind} on a cached unstarted window aged past the grace"
        );
    }
    assert_eq!(
        marker(CODEX_KIND, &week_at(now, 40), &codex(25 * hour)),
        RedeemForecast::Manual,
        "a credit a day and an hour out waits"
    );
}

#[test]
fn the_users_expiry_now_reads_the_selected_grant_and_a_window_it_clears() {
    let now = ts(1_700_000_000);
    let hour = Duration::from_secs(3_600);
    let mut five_hour_only = claude_credit(now, 12 * hour);
    five_hour_only.grants[0].clears = vec!["five_hour".to_owned()];
    assert_eq!(
        marker("claude", &week_at(now, 40), &five_hour_only),
        RedeemForecast::Now,
        "a selected grant clearing only the partly used 5h, expiring in 12h"
    );

    let selected = claude_credit(now, 60 * 24 * hour).grants.remove(0);
    let expiring = crate::agents::ResetGrant {
        count: 1,
        expiry: Some(now + 12 * hour),
        clears: selected.clears.clone(),
        paused: true,
        ..Default::default()
    };
    let pair = ResetCredits {
        count: 2,
        soonest_expiry: expiring.expiry,
        expiries: vec![now + 12 * hour, now + 60 * 24 * hour],
        effect: RedeemEffect::KeepsSchedule,
        grants: vec![expiring, selected],
    };
    assert_eq!(
        marker("claude", &week_at(now, 40), &pair),
        RedeemForecast::Manual,
        "the expiring grant is not the one a redemption claims"
    );
    assert_eq!(
        marker("claude", &week_at(now, 100), &pair),
        RedeemForecast::Now,
        "a dry week with blocked gain still lights beside an unselected expiring grant"
    );
    let mut near_reset = week_at(now, 95);
    near_reset.windows[1].resets_at = Some(now + 2 * hour);
    assert_eq!(
        marker("claude", &near_reset, &pair),
        RedeemForecast::Manual,
        "a week nearly spent and resetting within the minimum gain promises nothing"
    );
    near_reset.windows[1].used_percentage = Some(100);
    assert_eq!(
        marker("claude", &near_reset, &pair),
        RedeemForecast::Manual,
        "the unselected grant's doom is no reason to spend the selected one"
    );
}

#[test]
fn a_limit_only_grant_stays_unlit_until_a_window_is_dry() {
    let now = ts(1_700_000_000);
    let hour = Duration::from_secs(3_600);
    let limit_only = |credits: ResetCredits, usable_now| {
        let mut credits = credits;
        credits.grants[0].use_requires_limit = true;
        credits.grants[0].usable_now = usable_now;
        credits
    };
    for usable_now in [false, true] {
        assert_eq!(
            marker(
                "claude",
                &week_at(now, 40),
                &limit_only(claude_credit(now, 12 * hour), usable_now)
            ),
            RedeemForecast::Manual,
            "expiring, not dry, usable now: {usable_now}"
        );
        assert_eq!(
            marker(
                "claude",
                &week_at(now, 95),
                &limit_only(claude_credit(now, 5 * 24 * hour), usable_now)
            ),
            RedeemForecast::Manual,
            "under 10% left, usable now: {usable_now}"
        );
    }
    assert_eq!(
        marker(
            "claude",
            &week_at(now, 100),
            &limit_only(claude_credit(now, 5 * 24 * hour), true)
        ),
        RedeemForecast::Now,
        "a dry window the provider accepts the grant on"
    );
}

#[test]
fn the_users_marker_fails_closed_on_each_refusing_or_missing_fact() {
    let now = ts(1_700_000_000);
    let day = Duration::from_secs(86_400);
    let dry = week_at(now, 100);
    type Refuse = fn(&mut crate::agents::ResetGrant);
    let refusals: [(&str, Refuse); 7] = [
        ("cached before the claim facts", |grant| {
            *grant = crate::agents::ResetGrant {
                count: grant.count,
                expiry: grant.expiry,
                clears: grant.clears.clone(),
                ..Default::default()
            }
        }),
        ("cooldown running", |grant| {
            grant.cooldown_until = Some(ts(1_700_000_000) + Duration::from_secs(600))
        }),
        ("paused", |grant| grant.paused = true),
        ("not started", |grant| {
            grant.starts_at = Some(ts(1_700_000_000) + Duration::from_secs(600))
        }),
        ("not usable", |grant| grant.usable_now = false),
        ("does not clear the dry week", |grant| {
            grant.clears = vec!["five_hour".to_owned()]
        }),
        ("not selected", |grant| grant.selected = false),
    ];
    assert_eq!(
        marker("claude", &dry, &claude_credit(now, 5 * day)),
        RedeemForecast::Now
    );
    for (case, refuse) in refusals {
        let mut credits = claude_credit(now, 5 * day);
        refuse(&mut credits.grants[0]);
        assert_eq!(
            marker("claude", &dry, &credits),
            RedeemForecast::Manual,
            "{case}"
        );
    }
    let older_build = ResetCredits {
        grants: Vec::new(),
        ..claude_credit(now, 5 * day)
    };
    assert_eq!(
        marker("claude", &dry, &older_build),
        RedeemForecast::Manual,
        "a record an older build rewrote without its grants"
    );
    assert_eq!(
        marker("antigravity", &dry, &older_build),
        RedeemForecast::Manual,
        "an unserved provider fails closed without a selected claimable grant"
    );
    assert_eq!(
        marker("antigravity", &dry, &claude_credit(now, 5 * day)),
        RedeemForecast::Now,
        "an unserved provider lights when its selected grant is claimable"
    );
}

fn limit_stopped_agent(
    kind: &str,
    class: crate::agents::TurnErrorClass,
) -> crate::agents::AgentState {
    let mut agent = crate::sidebar::test_support::root_agent(kind, "sess", None);
    agent.last_activity = ts(1_700_000_000) - Duration::from_secs(60);
    agent.last_seen = agent.last_activity;
    agent.context = Some(crate::agents::AgentContext {
        source: kind.to_owned(),
        turn_error: Some(crate::agents::AgentTurnError {
            model: None,
            ended_turn: false,
            class,
            at: ts(1_700_000_000) - Duration::from_secs(30),
            label: Some("limit".to_owned()),
            refill_at: None,
        }),
        observed_at: ts(1_700_000_000) - Duration::from_secs(30),
        ..Default::default()
    });
    agent
}

#[test]
fn projection_marks_a_lit_login_waiting_only_for_its_own_limit_stopped_agent() {
    use crate::agents::TurnErrorClass;
    let now = ts(1_700_000_000);
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let claude: LoginKey = "claude@default".parse().unwrap();
    let credits = claude_credit(now, Duration::from_secs(5 * 86_400));
    seed_credit_entry(&runtime, &claude, credits.clone(), None, now);
    let mut rates = crate::agents::account::RateLimitsCache::default();
    rates.entries.insert(
        claude.clone().into(),
        crate::agents::account::RateLimitCacheEntry {
            limits: AgentRateLimits {
                windows: week_at(now, 100).windows,
            },
            ..Default::default()
        },
    );
    write_temp_then_rename_cache(
        &crate::agents::account::RateLimitsCache::shared_path(&runtime),
        &rates,
    )
    .unwrap();
    let mut panel = crate::sidebar::test_support::provider_panel("claude", Vec::new());
    panel.reset_credits = Some(credits);
    let mut scoped = crate::sidebar::test_support::provider_panel("pi", Vec::new());
    scoped.account_scope = crate::agents::ProviderAccountScope::sub_provider("anthropic", "oauth");
    scoped.reset_credits = panel.reset_credits.clone();
    panel.alternates = vec![scoped.clone()];
    let mut budget_parked = crate::sidebar::test_support::root_agent("claude", "sess", None);
    budget_parked.budget_park = Some(crate::agents::BudgetPark {
        cap_usd: 5.0,
        spend_usd: 6.0,
        window: crate::agents::BudgetWindow::Day,
        at: now,
        scope: crate::agents::BudgetScope::Account,
        account_kind: None,
        resets_at: None,
        reset_window: None,
    });
    let mut ended = limit_stopped_agent("claude", TurnErrorClass::PausedRateLimit);
    ended.ended_at = Some(now);
    for (agents, expected) in [
        (Vec::new(), RedeemForecast::Now),
        (
            vec![limit_stopped_agent(
                "codex",
                TurnErrorClass::PausedRateLimit,
            )],
            RedeemForecast::Now,
        ),
        (vec![budget_parked], RedeemForecast::Now),
        (vec![ended], RedeemForecast::Now),
        (
            vec![limit_stopped_agent(
                "claude",
                TurnErrorClass::PausedRateLimit,
            )],
            RedeemForecast::NowWaiting,
        ),
        (
            vec![limit_stopped_agent(
                "claude",
                TurnErrorClass::PausedSpendLimit,
            )],
            RedeemForecast::NowWaiting,
        ),
    ] {
        for agent in &agents {
            assert_eq!(
                crate::harness::auto_continue::limit_marker_active(agent, now),
                agent.context.is_some(),
                "fixture: only the turn-error rows are stopped on a limit"
            );
        }
        let mut snapshot =
            SidebarSnapshot::build_with_agents(runtime.workspace_id.clone(), agents, now);
        snapshot.providers = vec![panel.clone(), scoped.clone()];
        project_redeem_forecasts(
            &mut snapshot,
            &runtime,
            &AutoRedeemConfig::default(),
            &RoomLoginSet::native(),
        );
        assert_eq!(snapshot.providers[0].redeem_forecast, Some(expected));
        assert_eq!(snapshot.providers[0].alternates[0].redeem_forecast, None);
        assert_eq!(snapshot.providers[1].redeem_forecast, None, "scoped panel");
    }
}

#[test]
fn every_auto_redeemer_has_a_registered_reset_credit_redeemer() {
    for redeemer in REDEEMERS {
        let definition = crate::agents::find_definition(redeemer.kind)
            .unwrap_or_else(|| panic!("REDEEMERS kind `{}` is not registered", redeemer.kind));
        assert!(
            definition.reset_credit_redeemer().is_some(),
            "REDEEMERS kind `{}` has no reset_credit_redeemer",
            redeemer.kind
        );
    }
}

fn kind(name: &str) -> AgentKind {
    AgentKind::new_unchecked(name)
}

fn policy(level: RedeemLevel, min_gain_secs: u64, spend_order: SpendOrder) -> RedeemPolicy {
    RedeemPolicy {
        level,
        min_gain: Duration::from_secs(min_gain_secs),
        spend_order,
    }
}

const HOUR: u64 = 3_600;

#[test]
fn every_provider_defaults_to_rescue_with_a_72h_gain_and_credits_first() {
    let config: AutoRedeemConfig = toml::from_str("").unwrap();
    assert_eq!(config, AutoRedeemConfig::default());
    for name in ["codex", "claude"] {
        assert_eq!(
            redeem_policy(&config, &kind(name)),
            policy(RedeemLevel::Rescue, 72 * HOUR, SpendOrder::CreditsFirst),
            "{name}"
        );
    }
}

#[test]
fn a_provider_subtable_overrides_only_the_keys_it_sets() {
    let table = "level = \"gain\"\nmin_gain = \"4h\"\nspend_order = \"resets_first\"\n";
    for (subtable, expected) in [
        (
            "level = \"paced\"",
            policy(RedeemLevel::Paced, 4 * HOUR, SpendOrder::ResetsFirst),
        ),
        (
            "min_gain = \"1d\"",
            policy(RedeemLevel::Gain, 24 * HOUR, SpendOrder::ResetsFirst),
        ),
        (
            "spend_order = \"credits_first\"",
            policy(RedeemLevel::Gain, 4 * HOUR, SpendOrder::CreditsFirst),
        ),
    ] {
        let config: AutoRedeemConfig =
            toml::from_str(&format!("{table}[codex]\n{subtable}\n")).unwrap();
        assert_eq!(
            redeem_policy(&config, &kind("codex")),
            expected,
            "{subtable}"
        );
    }
}

#[test]
fn claude_runs_paced_as_gain_and_warns_only_where_its_own_subtable_sets_it() {
    let inherited: AutoRedeemConfig = toml::from_str("level = \"paced\"\n").unwrap();
    assert_eq!(
        redeem_policy(&inherited, &kind("codex")).level,
        RedeemLevel::Paced
    );
    assert_eq!(
        redeem_policy(&inherited, &kind("claude")).level,
        RedeemLevel::Gain
    );
    assert!(provider_warnings(&inherited).is_empty());

    let gain: AutoRedeemConfig = toml::from_str("[claude]\nlevel = \"gain\"\n").unwrap();
    assert_eq!(
        redeem_policy(&gain, &kind("claude")).level,
        RedeemLevel::Gain
    );
    assert!(provider_warnings(&gain).is_empty());

    let own: AutoRedeemConfig =
        toml::from_str("[claude]\nlevel = \"paced\"\nmin_gain = \"1d\"\n").unwrap();
    assert_eq!(
        redeem_policy(&own, &kind("claude")),
        policy(RedeemLevel::Gain, 24 * HOUR, SpendOrder::CreditsFirst)
    );
    assert_eq!(
        provider_warnings(&own),
        [(
            "harness.auto_redeem.claude.level".to_owned(),
            "`harness.auto_redeem.claude.level = \"paced\"` runs as `gain`: a claude reset \
             credit keeps the window's schedule, so there is nothing to pace"
                .to_owned()
        )]
    );
}

#[test]
fn a_subtable_for_a_provider_that_cannot_redeem_warns_and_is_ignored() {
    let config: AutoRedeemConfig = toml::from_str(
        "[codex]\nlevel = \"paced\"\n[antigravity]\nlevel = \"gain\"\nmin_gain = \"1h\"\n",
    )
    .unwrap();
    let warnings = provider_warnings(&config);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let (setting, message) = &warnings[0];
    assert_eq!(setting, "harness.auto_redeem.antigravity");
    assert_eq!(
        message,
        "`[harness.auto_redeem.antigravity]` is ignored: antigravity has no automatic \
         reset-credit redemption; remove the table"
    );
    assert_eq!(
        redeem_policy(&config, &kind("antigravity")),
        policy(RedeemLevel::Rescue, 72 * HOUR, SpendOrder::CreditsFirst)
    );
}

#[test]
fn idle_claude_limit_only_grant_rescues_when_cached_window_is_spent() {
    let now = ts(1_700_000_000);
    let dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let key = |name: &str| format!("claude@{name}").parse::<LoginKey>().unwrap();
    let mut lifted_entry = rate_limit_entry(&[(300, 100), (10_080, 100)], now);
    for window in &mut lifted_entry.limits.windows {
        window.resets_at = Some(now - Duration::from_secs(60));
    }
    let mut five_hour_lifted = rate_limit_entry(&[(300, 40), (10_080, 100)], now);
    five_hour_lifted.limits.windows[0].resets_at = Some(now - Duration::from_secs(60));
    let mut cache = crate::agents::account::RateLimitsCache::default();
    cache.entries.extend([
        (key("spent").into(), rate_limit_entry(&[(10_080, 100)], now)),
        (key("open").into(), rate_limit_entry(&[(10_080, 40)], now)),
        (key("lifted_limit").into(), lifted_entry.clone()),
        (key("lifted_normal").into(), lifted_entry),
        (key("five_hour_lifted_normal").into(), five_hour_lifted),
    ]);
    write_temp_then_rename_cache(
        &crate::agents::account::RateLimitsCache::shared_path(&runtime),
        &cache,
    )
    .unwrap();

    let dying_normal = claude_credit(now, Duration::from_secs(20 * 60));
    let mut dying_limit_only = dying_normal.clone();
    dying_limit_only.grants[0].use_requires_limit = true;
    let mut dying_five_hour = dying_normal.clone();
    dying_five_hour.grants[0].clears = vec!["five_hour".to_owned()];

    let idle_credits = BTreeMap::from([
        (key("spent"), dying_limit_only.clone()),
        (key("open"), dying_limit_only.clone()),
        (key("lifted_limit"), dying_limit_only),
        (key("lifted_normal"), dying_normal),
        (key("five_hour_lifted_normal"), dying_five_hour),
    ]);

    let mut spawned = Vec::new();
    redeem_credits_with(
        &[],
        &idle_credits,
        &runtime,
        &crate::agents::RoomLoginSet::native(),
        &config_at(RedeemLevel::Rescue),
        now,
        |_, key, reason, _| {
            spawned.push((key.to_string(), reason));
            true
        },
    );

    assert_eq!(
        spawned,
        [
            (
                "claude@five_hour_lifted_normal".to_owned(),
                RedeemReason::ExpiryRescue
            ),
            (
                "claude@lifted_normal".to_owned(),
                RedeemReason::ExpiryRescue
            ),
            ("claude@spent".to_owned(), RedeemReason::ExpiryRescue),
        ]
    );
}
