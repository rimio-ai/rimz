use jiff::Timestamp;

use crate::agents::context::PaceReading;
use crate::agents::{Entitlement, ExtraCredits, RateLimitWindow, WalletBalance};

use super::SidebarProviderPanel;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ProviderBudget<'a> {
    Undecided,
    Lapsed {
        since: Option<Timestamp>,
    },
    Api {
        credits: CreditDisplay,
        balances: Vec<BalanceBar<'a>>,
    },
    Pending(&'a [String]),
    Bars(Vec<ProviderBar<'a>>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ProviderBar<'a> {
    Window {
        window: &'a RateLimitWindow,
        reading: WindowReading,
    },
    Extra(CreditDisplay),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum WindowReading {
    Lifted,
    Unknown,
    Draining {
        remaining: u8,
        resets_at: Option<Timestamp>,
        pace: Option<PaceReading>,
        sub_caps: Vec<u8>,
        ceiling: Option<u8>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BalanceBarKind {
    Normal,
    Bonus,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BalanceBar<'a> {
    pub kind: BalanceBarKind,
    pub currency: &'a str,
    pub amount: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CreditDisplay {
    Off,
    Missing,
    Unknown,
    Unlimited,
    Balance(f64),
    Drain { left: f64, percentage: u8 },
}

impl CreditDisplay {
    pub(super) fn classify(credits: Option<&ExtraCredits>) -> Self {
        let credits = match credits {
            Some(ExtraCredits::Unlimited) => return Self::Unlimited,
            Some(credits) => credits,
            None => return Self::Missing,
        };
        if credits.is_disabled() {
            return Self::Off;
        }
        if let Some(left) = credits.remaining_usd_left() {
            return match credits.remaining_percentage() {
                Some(percentage) => Self::Drain {
                    left,
                    percentage: percentage.max(u8::from(left > 0.0)),
                },
                None => Self::Balance(left),
            };
        }
        if credits.limit_usd().is_some() {
            Self::Unknown
        } else {
            Self::Unlimited
        }
    }

    pub(super) fn is_available(self) -> bool {
        match self {
            Self::Unlimited => true,
            Self::Balance(left) | Self::Drain { left, .. } => left > 0.0,
            Self::Off | Self::Missing | Self::Unknown => false,
        }
    }
}

impl SidebarProviderPanel {
    pub(crate) fn budget(&self, now: Timestamp) -> ProviderBudget<'_> {
        if self.undecided {
            return ProviderBudget::Undecided;
        }
        if let Entitlement::Lapsed { since_ms } = self.entitlement {
            let since = i64::try_from(since_ms)
                .ok()
                .and_then(|millis| Timestamp::from_millisecond(millis).ok());
            return ProviderBudget::Lapsed { since };
        }
        let credits = CreditDisplay::classify(self.extra_credits.as_ref());
        if !self.metered {
            return ProviderBudget::Api {
                credits,
                balances: self
                    .balance
                    .as_deref()
                    .map_or_else(Vec::new, select_balance_bars),
            };
        }
        if self.windows.is_empty() {
            return ProviderBudget::Pending(&self.window_placeholders);
        }
        let (sub_caps, mut windows): (Vec<_>, Vec<_>) = self
            .windows
            .iter()
            .partition(|window| window.scope.is_some() && window.duration_mins.is_some());
        if windows.iter().any(|window| !window.lifted) {
            windows.retain(|window| !window.lifted);
        }
        let bars = select_provider_bars(credits, &windows, |window| {
            window_reading(
                window,
                &sub_caps,
                longer_window_limit(self, window, now),
                now,
            )
        });
        ProviderBudget::Bars(bars)
    }

    pub(super) fn has_reported_usage_windows(&self, now: Timestamp) -> bool {
        let ProviderBudget::Bars(bars) = self.budget(now) else {
            return false;
        };
        bars.iter().any(|bar| {
            matches!(
                bar,
                ProviderBar::Window {
                    reading: WindowReading::Lifted | WindowReading::Draining { .. },
                    ..
                }
            )
        })
    }

    pub(super) fn has_reported_credits(&self) -> bool {
        self.extra_credits.as_ref().is_some_and(|credits| {
            matches!(
                credits,
                ExtraCredits::Unlimited
                    | ExtraCredits::Disabled
                    | ExtraCredits::Known {
                        used_usd: Some(_),
                        ..
                    }
                    | ExtraCredits::Known {
                        remaining_usd: Some(_),
                        ..
                    }
            )
        }) || self
            .reset_credits
            .as_ref()
            .is_some_and(|credits| credits.count > 0)
            || self
                .balance
                .as_ref()
                .is_some_and(|wallets| !wallets.is_empty())
    }
}

fn select_balance_bars(wallets: &[WalletBalance]) -> Vec<BalanceBar<'_>> {
    let mut bars: Vec<BalanceBar<'_>> = wallets
        .iter()
        .map(|wallet| BalanceBar {
            kind: BalanceBarKind::Normal,
            currency: wallet.currency.as_str(),
            amount: wallet.amount,
        })
        .collect();
    for wallet in wallets {
        if let Some(bonus) = wallet.bonus.filter(|bonus| *bonus > 0.0) {
            bars.push(BalanceBar {
                kind: BalanceBarKind::Bonus,
                currency: wallet.currency.as_str(),
                amount: bonus,
            });
        }
    }
    bars
}

fn select_provider_bars<'a>(
    credits: CreditDisplay,
    windows: &[&'a RateLimitWindow],
    read: impl Fn(&RateLimitWindow) -> WindowReading,
) -> Vec<ProviderBar<'a>> {
    let bar = |window: &'a RateLimitWindow| ProviderBar::Window {
        window,
        reading: read(window),
    };
    if windows.iter().any(|window| window.scope.is_some()) {
        return windows.iter().copied().map(bar).collect();
    }
    let Some(&first) = windows.first() else {
        return Vec::new();
    };
    let second = windows.get(1).copied().unwrap_or(first);

    if let Some(longest_spent) = windows
        .iter()
        .copied()
        .filter(|window| window.is_spent())
        .max_by_key(|window| window.duration_mins.unwrap_or(0))
    {
        if credits.is_available() {
            return vec![bar(longest_spent), ProviderBar::Extra(credits)];
        }
        if !std::ptr::eq(first, longest_spent) {
            let gates_first = first
                .duration_mins
                .filter(|mins| *mins > 0)
                .zip(longest_spent.duration_mins)
                .is_some_and(|(short, long)| long > short);
            if gates_first {
                return vec![bar(longest_spent)];
            }
            return provider_window_pair(first, longest_spent, bar);
        }
    }
    provider_window_pair(first, second, bar)
}

fn provider_window_pair<'a>(
    left: &'a RateLimitWindow,
    right: &'a RateLimitWindow,
    bar: impl Fn(&'a RateLimitWindow) -> ProviderBar<'a>,
) -> Vec<ProviderBar<'a>> {
    if std::ptr::eq(left, right) {
        vec![bar(left)]
    } else {
        vec![bar(left), bar(right)]
    }
}

#[derive(Clone, Copy)]
enum LongerWindowLimit {
    None,
    Spent,
    Ceiling(u8),
}

fn longer_window_limit(
    panel: &SidebarProviderPanel,
    window: &RateLimitWindow,
    now: Timestamp,
) -> LongerWindowLimit {
    if window.scope.is_some() {
        return LongerWindowLimit::None;
    }
    let Some(mins) = window.duration_mins.filter(|mins| *mins > 0) else {
        return LongerWindowLimit::None;
    };
    let ceiling_axis = window
        .amount
        .zip(window.remaining_percentage(now))
        .filter(|_| !window.lifted);
    let mut ceiling_remaining: Option<u64> = None;
    for other in panel.windows.iter().filter(|other| {
        other.scope.is_none()
            && other
                .duration_mins
                .is_some_and(|other_mins| other_mins > mins)
    }) {
        if other.is_spent() {
            return LongerWindowLimit::Spent;
        }
        let Some((short, shown_remaining)) = ceiling_axis else {
            continue;
        };
        let Some(long) = other
            .amount
            .filter(|_| !other.lifted && other.used_percentage.is_some())
        else {
            continue;
        };
        let remaining = long.limit.saturating_sub(long.used);
        if u128::from(remaining) * 100 < u128::from(shown_remaining) * u128::from(short.limit) {
            ceiling_remaining =
                Some(ceiling_remaining.map_or(remaining, |prior| prior.min(remaining)));
        }
    }
    match (ceiling_remaining, ceiling_axis) {
        (Some(remaining), Some((short, _))) => LongerWindowLimit::Ceiling(
            (u128::from(remaining) * 100 / u128::from(short.limit)).max(1) as u8,
        ),
        _ => LongerWindowLimit::None,
    }
}

fn window_reading(
    window: &RateLimitWindow,
    sub_caps: &[&RateLimitWindow],
    longer: LongerWindowLimit,
    now: Timestamp,
) -> WindowReading {
    let forced_spent = matches!(longer, LongerWindowLimit::Spent);
    if window.lifted {
        return WindowReading::Lifted;
    }
    if !forced_spent && window.used_percentage.is_none() {
        return WindowReading::Unknown;
    }
    let remaining = if forced_spent {
        0
    } else {
        window.remaining_percentage(now).unwrap_or(0)
    };
    let resets_at = window
        .resets_at
        .filter(|_| !forced_spent && !window.not_started(now));
    WindowReading::Draining {
        remaining,
        resets_at,
        pace: resets_at.and_then(|_| window.pace(now)),
        sub_caps: sub_caps
            .iter()
            .filter(|sub| sub.sub_cap_of(window))
            .filter_map(|sub| Some(100u8.saturating_sub(sub.used_percentage?)))
            .collect(),
        ceiling: match longer {
            LongerWindowLimit::Ceiling(remaining_pct) => Some(remaining_pct),
            LongerWindowLimit::None | LongerWindowLimit::Spent => None,
        },
    }
}
