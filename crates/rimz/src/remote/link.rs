use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ids::LinkTier;
use crate::mux::CommandSpec;
use crate::sock;

use super::{RemoteTarget, env_ms};

const LINK_SCHEMA_VERSION: &str = "rimz.link.v1";
const LINK_STATS_FILE: &str = "link-stats.json";
pub const LINK_STATS_EXPIRE: Duration = Duration::from_secs(120);
pub(super) const LINK_PROBE_INTERVAL: Duration = Duration::from_secs(2);
const LINK_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const LINK_BLACKOUT_AFTER: Duration = Duration::from_secs(8);
const LINK_WINDOW: usize = 30;

const PROBE_INTERVAL_ENV: &str = "RIMZ_REMOTE_PROBE_MS";
const PROBE_TIMEOUT_ENV: &str = "RIMZ_REMOTE_PROBE_TIMEOUT_MS";
const BLACKOUT_AFTER_ENV: &str = "RIMZ_REMOTE_BLACKOUT_MS";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkStats {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u32>,
    pub miss_pct: u16,
    pub window: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkProbe {
    pub v: String,
    pub seq: u64,
    pub sent_at_ms: u64,
    pub stats: LinkStats,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forwards: Option<super::forward::ForwardRecord>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub opens_urls: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<u64>,
}

impl LinkProbe {
    fn new(seq: u64, sent_at_ms: u64, stats: LinkStats) -> Self {
        Self {
            v: LINK_SCHEMA_VERSION.to_owned(),
            seq,
            sent_at_ms,
            stats,
            forwards: None,
            opens_urls: false,
            idle_ms: None,
            interval_ms: None,
        }
    }

    pub fn version_ok(&self) -> bool {
        self.v == LINK_SCHEMA_VERSION
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortsScope {
    Room,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkAck {
    pub v: String,
    pub seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports: Option<Vec<u16>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports_scope: Option<PortsScope>,
}

impl LinkAck {
    pub fn new(seq: u64) -> Self {
        Self {
            v: LINK_SCHEMA_VERSION.to_owned(),
            seq,
            ports: None,
            ports_scope: None,
        }
    }

    pub fn with_ports(seq: u64, ports: Vec<u16>) -> Self {
        Self {
            v: LINK_SCHEMA_VERSION.to_owned(),
            seq,
            ports: Some(ports),
            ports_scope: Some(PortsScope::Room),
        }
    }

    fn version_ok(&self) -> bool {
        self.v == LINK_SCHEMA_VERSION
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkOpen {
    pub v: String,
    pub open: String,
}

impl LinkOpen {
    pub fn new(url: &str) -> Self {
        Self {
            v: LINK_SCHEMA_VERSION.to_owned(),
            open: url.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostLine {
    Ack(LinkAck),
    Open(LinkOpen),
}

pub fn parse_host_line(line: &str) -> Option<HostLine> {
    if let Ok(ack) = serde_json::from_str::<LinkAck>(line) {
        return ack.version_ok().then_some(HostLine::Ack(ack));
    }
    let open = serde_json::from_str::<LinkOpen>(line).ok()?;
    (open.v == LINK_SCHEMA_VERSION).then_some(HostLine::Open(open))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkStatsFile {
    pub v: String,
    pub received_at_ms: u64,
    pub client: String,
    pub stats: LinkStats,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forwards: Option<super::forward::ForwardRecord>,
}

impl LinkStatsFile {
    pub fn new(received_at_ms: u64, client: String, stats: LinkStats) -> Self {
        Self {
            v: LINK_SCHEMA_VERSION.to_owned(),
            received_at_ms,
            client,
            stats,
            forwards: None,
        }
    }

    pub fn version_ok(&self) -> bool {
        self.v == LINK_SCHEMA_VERSION
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkEvent {
    FirstAck,
    Blackout(Duration),
    Recovered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionLinkAction {
    NotifyBlackout(Duration),
    NotifyTransportLoss,
    Restore,
    VerifyZombie,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionLinkUpdate {
    pub actions: Vec<SessionLinkAction>,
    pub next_deadline: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutageState {
    Clear,
    Blackout,
    TransportLost,
}

#[derive(Clone, Debug)]
pub struct SessionLinkState {
    gatetime: Duration,
    zombie_interval: Option<Duration>,
    established: bool,
    gatetime_observed: bool,
    zombie_watch: bool,
    next_zombie_verification: Duration,
    outage: OutageState,
    restore_outage_at_gatetime: bool,
}

impl SessionLinkState {
    pub fn new(gatetime: Duration, zombie_interval: Option<Duration>) -> Self {
        Self {
            gatetime,
            zombie_interval,
            established: false,
            gatetime_observed: false,
            zombie_watch: false,
            next_zombie_verification: Duration::ZERO,
            outage: OutageState::Clear,
            restore_outage_at_gatetime: false,
        }
    }

    pub fn begin_session(&mut self) -> SessionLinkUpdate {
        self.established = false;
        self.gatetime_observed = false;
        self.zombie_watch = false;
        self.next_zombie_verification = Duration::ZERO;
        self.restore_outage_at_gatetime = self.outage != OutageState::Clear;
        SessionLinkUpdate {
            actions: Vec::new(),
            next_deadline: Some(self.gatetime),
        }
    }

    pub fn advance(
        &mut self,
        elapsed: Duration,
        events: impl IntoIterator<Item = LinkEvent>,
    ) -> SessionLinkUpdate {
        let mut actions = Vec::new();
        self.observe_gatetime(elapsed, &mut actions);
        for event in events {
            self.observe_event(event, &mut actions);
        }
        self.schedule_zombie_verification(elapsed, &mut actions);
        SessionLinkUpdate {
            actions,
            next_deadline: self.next_deadline(),
        }
    }

    pub fn finish(
        &mut self,
        elapsed: Duration,
        events: impl IntoIterator<Item = LinkEvent>,
    ) -> (bool, bool) {
        for event in events {
            if matches!(event, LinkEvent::FirstAck) {
                self.established = true;
            }
        }
        let lived_past_gatetime = elapsed >= self.gatetime;
        self.established |= lived_past_gatetime;
        (self.established, lived_past_gatetime)
    }

    pub fn transport_lost(&mut self) -> Option<SessionLinkAction> {
        match self.outage {
            OutageState::Clear | OutageState::Blackout => {
                self.outage = OutageState::TransportLost;
                Some(SessionLinkAction::NotifyTransportLoss)
            }
            OutageState::TransportLost => None,
        }
    }

    fn observe_gatetime(&mut self, elapsed: Duration, actions: &mut Vec<SessionLinkAction>) {
        if self.gatetime_observed || elapsed < self.gatetime {
            return;
        }
        self.gatetime_observed = true;
        self.established = true;
        if self.restore_outage_at_gatetime {
            self.restore(actions);
        }
    }

    fn observe_event(&mut self, event: LinkEvent, actions: &mut Vec<SessionLinkAction>) {
        match event {
            LinkEvent::FirstAck => {
                self.established = true;
                self.zombie_watch = false;
                self.restore(actions);
            }
            LinkEvent::Blackout(duration) => {
                self.zombie_watch = true;
                if self.outage == OutageState::Clear {
                    self.outage = OutageState::Blackout;
                    actions.push(SessionLinkAction::NotifyBlackout(duration));
                }
            }
            LinkEvent::Recovered => {
                self.zombie_watch = false;
                self.restore(actions);
            }
        }
    }

    fn restore(&mut self, actions: &mut Vec<SessionLinkAction>) {
        if self.outage != OutageState::Clear {
            self.outage = OutageState::Clear;
            self.restore_outage_at_gatetime = false;
            actions.push(SessionLinkAction::Restore);
        }
    }

    fn schedule_zombie_verification(
        &mut self,
        elapsed: Duration,
        actions: &mut Vec<SessionLinkAction>,
    ) {
        let Some(interval) = self.zombie_interval else {
            return;
        };
        if self.zombie_watch && self.established && elapsed >= self.next_zombie_verification {
            self.next_zombie_verification = elapsed + interval;
            actions.push(SessionLinkAction::VerifyZombie);
        }
    }

    fn next_deadline(&self) -> Option<Duration> {
        let gatetime = (!self.gatetime_observed).then_some(self.gatetime);
        let zombie = (self.zombie_watch && self.zombie_interval.is_some() && self.established)
            .then_some(self.next_zombie_verification);
        match (gatetime, zombie) {
            (Some(gatetime), Some(zombie)) => Some(gatetime.min(zombie)),
            (Some(deadline), None) | (None, Some(deadline)) => Some(deadline),
            (None, None) => None,
        }
    }
}

pub(crate) fn link_tier(rtt_ms: Option<u32>, miss_pct: u16) -> LinkTier {
    let rtt = match rtt_ms {
        Some(ms) if ms > 400 => LinkTier::Bad,
        Some(ms) if ms > 150 => LinkTier::Degraded,
        _ => LinkTier::Good,
    };
    let miss = if miss_pct > 10 {
        LinkTier::Bad
    } else if miss_pct >= 1 {
        LinkTier::Degraded
    } else {
        LinkTier::Good
    };
    rtt.max(miss)
}

pub(crate) fn link_badge_heat(rtt_ms: Option<u32>, miss_pct: u16) -> Option<f32> {
    let rtt = rtt_ms?;
    let latency = axis_badge_heat(rtt, 100, 400);
    let loss = axis_badge_heat(u32::from(miss_pct), 0, 30);
    Some(latency.max(loss))
}

fn axis_badge_heat(value: u32, calm: u32, alarm: u32) -> f32 {
    if value <= calm {
        0.0
    } else {
        ((value - calm) as f32 / (alarm - calm) as f32).min(1.0)
    }
}

pub fn stats_path(runtime: &crate::RuntimePaths) -> PathBuf {
    runtime.lane_path(LINK_STATS_FILE)
}

pub fn validated_control_path() -> std::result::Result<PathBuf, sock::SocketPathTooLong> {
    validated_control_path_under(&crate::disk::paths::runtime_rimz_root(), std::process::id())
}

fn validated_control_path_under(
    runtime_root: &Path,
    pid: u32,
) -> std::result::Result<PathBuf, sock::SocketPathTooLong> {
    let path = control_path_under(runtime_root, pid);
    sock::validate_socket_path(&path)?;
    Ok(path)
}

fn control_path_under(runtime_root: &Path, pid: u32) -> PathBuf {
    runtime_root.join("link").join(format!("link-{pid}.sock"))
}

pub fn control_check_spec(target: &RemoteTarget, control_path: &Path) -> CommandSpec {
    super::control_command(target, control_path, &["check"])
}

pub fn probe_stream_spec(target: &RemoteTarget, control_path: &Path) -> CommandSpec {
    super::control_helper(target, control_path, &[], "link-stats ingest")
}

pub fn probe_interval_from_env() -> Option<Duration> {
    super::env_interval_ms(PROBE_INTERVAL_ENV, LINK_PROBE_INTERVAL)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeOutcome {
    Pending { seq: u64, sent_at_ms: u64 },
    Ack { sent_at_ms: u64 },
    Miss { sent_at_ms: u64 },
}

#[derive(Clone, Debug)]
struct ProbeWindow {
    outcomes: VecDeque<ProbeOutcome>,
    ewma_ms: Option<f64>,
    reported_ms: Option<u32>,
    discard_next_ack_sample: bool,
    last_ack_at_ms: Option<u64>,
    timeout: Duration,
}

impl ProbeWindow {
    fn with_timeout(timeout: Duration) -> Self {
        Self {
            outcomes: VecDeque::new(),
            ewma_ms: None,
            reported_ms: None,
            discard_next_ack_sample: true,
            last_ack_at_ms: None,
            timeout,
        }
    }

    fn begin_stream(&mut self) {
        self.discard_next_ack_sample = true;
    }

    fn record_sent(&mut self, seq: u64, at_ms: u64) {
        self.outcomes.push_back(ProbeOutcome::Pending {
            seq,
            sent_at_ms: at_ms,
        });
        self.trim();
    }

    fn record_ack(&mut self, seq: u64, at_ms: u64) -> bool {
        let Some(sent_at_ms) = self.outcomes.iter_mut().find_map(|outcome| match *outcome {
            ProbeOutcome::Pending {
                seq: pending,
                sent_at_ms,
            } if pending == seq => {
                *outcome = ProbeOutcome::Ack { sent_at_ms };
                Some(sent_at_ms)
            }
            _ => None,
        }) else {
            return false;
        };
        let rtt = at_ms.saturating_sub(sent_at_ms);
        self.update_rtt(rtt.min(u64::from(u32::MAX)) as u32);
        self.last_ack_at_ms = Some(at_ms);
        true
    }

    fn expire(&mut self, now_ms: u64) {
        let timeout_ms = self.timeout.as_millis() as u64;
        for outcome in &mut self.outcomes {
            if let ProbeOutcome::Pending { sent_at_ms, .. } = *outcome
                && now_ms.saturating_sub(sent_at_ms) >= timeout_ms
            {
                *outcome = ProbeOutcome::Miss { sent_at_ms };
            }
        }
    }

    fn stats(&self) -> LinkStats {
        let mut settled: u16 = 0;
        let mut misses: u16 = 0;
        for outcome in &self.outcomes {
            match outcome {
                ProbeOutcome::Ack { .. } => settled = settled.saturating_add(1),
                ProbeOutcome::Miss { .. } => {
                    settled = settled.saturating_add(1);
                    misses = misses.saturating_add(1);
                }
                ProbeOutcome::Pending { .. } => {}
            }
        }
        let miss_pct = if settled == 0 {
            0
        } else {
            ((u32::from(misses) * 100) / u32::from(settled)) as u16
        };
        LinkStats {
            rtt_ms: self.reported_ms,
            miss_pct,
            window: settled,
        }
    }

    fn blackout_ms(&self, now_ms: u64) -> u64 {
        if let Some(last_ack) = self.last_ack_at_ms {
            return now_ms.saturating_sub(last_ack);
        }
        self.outcomes
            .iter()
            .map(|outcome| match outcome {
                ProbeOutcome::Pending { sent_at_ms, .. }
                | ProbeOutcome::Ack { sent_at_ms }
                | ProbeOutcome::Miss { sent_at_ms } => *sent_at_ms,
            })
            .min()
            .map(|first| now_ms.saturating_sub(first))
            .unwrap_or(0)
    }

    fn update_rtt(&mut self, rtt_ms: u32) {
        if std::mem::take(&mut self.discard_next_ack_sample) {
            return;
        }

        let sample = f64::from(rtt_ms);
        let ewma = match self.ewma_ms {
            Some(prev) => {
                let alpha = ewma_alpha(prev, sample);
                prev.mul_add(1.0 - alpha, sample * alpha)
            }
            None => sample,
        };
        self.ewma_ms = Some(ewma);
        self.update_reported_ms(ewma);
    }

    fn update_reported_ms(&mut self, ewma: f64) {
        const REPORTED_MS_HYSTERESIS: u32 = 8;

        let rounded = round_ewma(ewma);
        if self
            .reported_ms
            .is_none_or(|reported| reported.abs_diff(rounded) >= REPORTED_MS_HYSTERESIS)
        {
            self.reported_ms = Some(rounded);
        }
    }

    fn trim(&mut self) {
        while self.outcomes.len() > LINK_WINDOW {
            self.outcomes.pop_front();
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AckOutcome {
    pub accepted: bool,
    pub reported_rtt_changed: bool,
    pub events: Vec<LinkEvent>,
}

#[derive(Clone, Debug)]
pub struct LinkMonitor {
    window: ProbeWindow,
    blackout_after: Duration,
    seen_ack: bool,
    blackout_latched: bool,
    seq: u64,
}

impl LinkMonitor {
    pub fn from_env() -> Self {
        Self::with_timeout(
            env_ms(PROBE_TIMEOUT_ENV).unwrap_or(LINK_PROBE_TIMEOUT),
            env_ms(BLACKOUT_AFTER_ENV).unwrap_or(LINK_BLACKOUT_AFTER),
        )
    }

    fn with_timeout(timeout: Duration, blackout_after: Duration) -> Self {
        Self {
            window: ProbeWindow::with_timeout(timeout),
            blackout_after,
            seen_ack: false,
            blackout_latched: false,
            seq: 0,
        }
    }

    pub fn begin_stream(&mut self) {
        self.window.begin_stream();
    }

    pub fn next_probe(&mut self, now_ms: u64) -> LinkProbe {
        let seq = self.next_seq();
        let probe = LinkProbe::new(seq, now_ms, self.window.stats());
        self.window.record_sent(seq, now_ms);
        probe
    }

    pub fn stats_refresh_probe(&mut self, now_ms: u64) -> LinkProbe {
        let seq = self.next_seq();
        LinkProbe::new(seq, now_ms, self.window.stats())
    }

    pub fn record_ack(&mut self, seq: u64, now_ms: u64) -> AckOutcome {
        let before_rtt = self.window.reported_ms;
        if !self.window.record_ack(seq, now_ms) {
            return AckOutcome::default();
        }

        let mut events = Vec::new();
        if !self.seen_ack {
            self.seen_ack = true;
            events.push(LinkEvent::FirstAck);
        }
        if self.blackout_latched {
            self.blackout_latched = false;
            events.push(LinkEvent::Recovered);
        }

        AckOutcome {
            accepted: true,
            reported_rtt_changed: before_rtt != self.window.reported_ms,
            events,
        }
    }

    pub fn check_blackout(&mut self, now_ms: u64) -> Option<LinkEvent> {
        if !self.seen_ack {
            return None;
        }
        self.window.expire(now_ms);
        let blackout_ms = self.window.blackout_ms(now_ms);
        if blackout_ms >= self.blackout_after.as_millis() as u64 && !self.blackout_latched {
            self.blackout_latched = true;
            return Some(LinkEvent::Blackout(Duration::from_millis(blackout_ms)));
        }
        None
    }

    fn next_seq(&mut self) -> u64 {
        let seq = self.seq;
        self.seq = self.seq.saturating_add(1);
        seq
    }
}

fn ewma_alpha(prev: f64, sample: f64) -> f64 {
    const STABLE_ALPHA: f64 = 0.15;
    const FAST_ALPHA: f64 = 0.60;
    const STABLE_RELATIVE_DELTA: f64 = 0.08;
    const FAST_RELATIVE_DELTA: f64 = 0.50;

    let relative_delta = ((sample - prev).abs() / prev.max(1.0)).clamp(0.0, FAST_RELATIVE_DELTA);
    if relative_delta <= STABLE_RELATIVE_DELTA {
        return STABLE_ALPHA;
    }
    let ramp =
        (relative_delta - STABLE_RELATIVE_DELTA) / (FAST_RELATIVE_DELTA - STABLE_RELATIVE_DELTA);
    STABLE_ALPHA + (FAST_ALPHA - STABLE_ALPHA) * ramp
}

fn round_ewma(value: f64) -> u32 {
    value.round().clamp(0.0, f64::from(u32::MAX)) as u32
}

#[cfg(test)]
mod tests;
