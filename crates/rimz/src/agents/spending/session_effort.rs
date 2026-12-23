use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::disk::atomic::AtomicErr;
use crate::disk::paths::{RuntimePaths, SpendingHistoryPaths};
use crate::ids::{AgentKind, AgentSessionId};

use super::{EffortWindow, RoleTallies, aggregate, segments, session_roles};

pub(super) const RETAIN_SECS: u64 = 366 * 86_400;

static SEGMENTS: segments::SegmentMemo<SessionEffortRecord> = segments::SegmentMemo::new();

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEffortRecord {
    pub kind: AgentKind,
    pub session: AgentSessionId,
    pub at: Timestamp,
    #[serde(flatten)]
    pub event: SessionEffortEvent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SessionEffortEvent {
    Active {
        active_ms: u64,
    },
    FromUser,
    FromAgent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender_kind: Option<AgentKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sender_session: Option<AgentSessionId>,
    },
    Totals {
        active_ms: u64,
        from_user: u64,
        from_teammates: u64,
        to_teammates: u64,
    },
}

impl SessionEffortRecord {
    fn credits(&self) -> impl Iterator<Item = (&AgentKind, &AgentSessionId, EffortWindow)> {
        let mut received = EffortWindow::default();
        let mut sender = None;
        match &self.event {
            SessionEffortEvent::Active { active_ms } => received.active_ms = *active_ms,
            SessionEffortEvent::FromUser => received.from_user = 1,
            SessionEffortEvent::FromAgent {
                sender_kind,
                sender_session,
            } => {
                received.from_teammates = 1;
                sender =
                    sender_kind
                        .as_ref()
                        .zip(sender_session.as_ref())
                        .map(|(kind, session)| {
                            (
                                kind,
                                session,
                                EffortWindow {
                                    to_teammates: 1,
                                    ..Default::default()
                                },
                            )
                        });
            }
            SessionEffortEvent::Totals {
                active_ms,
                from_user,
                from_teammates,
                to_teammates,
            } => {
                received = EffortWindow {
                    active_ms: *active_ms,
                    from_user: *from_user,
                    from_teammates: *from_teammates,
                    to_teammates: *to_teammates,
                };
            }
        }
        std::iter::once((&self.kind, &self.session, received)).chain(sender)
    }
}

#[must_use = "durability barrier; check the result"]
pub(crate) fn record(paths: &RuntimePaths, record: &SessionEffortRecord) -> Result<(), AtomicErr> {
    let date = Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .date();
    let path = paths.shared_session_effort(date);
    let mut bytes = vec![b'\n'];
    serde_json::to_writer(&mut bytes, record)?;
    bytes.push(b'\n');
    super::history::append(&paths.spending_history, &path, &bytes)
}

pub fn read_segment(path: &Path) -> Vec<SessionEffortRecord> {
    std::fs::read(path)
        .map(|bytes| segments::decode(&bytes))
        .unwrap_or_default()
}

pub(super) fn load(
    paths: &SpendingHistoryPaths,
    now_secs: u64,
) -> Vec<Arc<Vec<SessionEffortRecord>>> {
    let Some(cutoff) = super::closed_days::utc_day(now_secs.saturating_sub(RETAIN_SECS)) else {
        return Vec::new();
    };
    segments::daily(&paths.effort_dir(), now_secs)
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, date)| *date >= cutoff)
        .map(|(path, _)| SEGMENTS.read(&path))
        .collect()
}

pub(super) fn fold(
    index: &session_roles::RoleIndex,
    tallies: &mut RoleTallies,
    now_secs: u64,
    window_starts: super::WindowStarts,
) {
    for record in index.effort.iter().flat_map(|segment| segment.iter()) {
        let Ok(second) = u64::try_from(record.at.as_second()) else {
            continue;
        };
        tallies.effort_since_secs = tallies
            .effort_since_secs
            .into_iter()
            .chain(Some(second))
            .min();
        if !aggregate::within_widest_window(second, now_secs) || second < window_starts.year {
            continue;
        }
        for (kind, session, credit) in record.credits() {
            if credit == EffortWindow::default() {
                continue;
            }
            let Some(role) = index
                .roles
                .get(kind)
                .and_then(|sessions| sessions.get(session))
            else {
                continue;
            };
            let owner = role
                .owner_placement()
                .filter(|_| credit.active_ms > 0)
                .map(|owner| {
                    (
                        owner,
                        EffortWindow {
                            active_ms: credit.active_ms,
                            ..Default::default()
                        },
                    )
                });
            for (placement, credit) in
                std::iter::once((role.placement(kind.as_str()), credit)).chain(owner)
            {
                tallies.with_entry(placement, |role_tally| {
                    let effort = &mut role_tally.effort;
                    for (start, window) in [
                        (window_starts.year, &mut effort.year),
                        (window_starts.month, &mut effort.month),
                        (window_starts.week, &mut effort.week),
                        (window_starts.day, &mut effort.day),
                    ] {
                        if second >= start {
                            window.merge(credit);
                        }
                    }
                });
            }
        }
    }
}

pub(super) fn maintain(hold: &super::history::Maintenance, now_secs: u64) -> Result<(), AtomicErr> {
    let day_before = |age| super::closed_days::utc_day(now_secs.saturating_sub(age));
    let (Some(retain_cutoff), Some(raw_cutoff)) = (
        day_before(RETAIN_SECS),
        day_before(aggregate::RAW_RETAIN_SECS),
    ) else {
        return Ok(());
    };
    let directory = hold.paths.effort_dir();
    let (expired, retained): (Vec<_>, Vec<_>) = segments::daily(&directory, now_secs)?
        .into_iter()
        .partition(|(_, date)| *date < retain_cutoff);
    segments::remove(&directory, expired.into_iter().map(|(path, _)| path))?;
    for (path, date) in retained {
        if date >= raw_cutoff {
            continue;
        }
        let records = SEGMENTS.read(&path);
        if records
            .iter()
            .all(|record| matches!(record.event, SessionEffortEvent::Totals { .. }))
        {
            continue;
        }
        let mut totals = BTreeMap::<_, (Timestamp, EffortWindow)>::new();
        for record in records.iter() {
            let date = record.at.to_zoned_datetime(TimeZone::UTC).date();
            for (kind, session, credit) in record.credits() {
                let (at, total) = totals
                    .entry((kind.clone(), session.clone(), date))
                    .or_insert((record.at, EffortWindow::default()));
                *at = (*at).max(record.at);
                total.merge(credit);
            }
        }
        let mut bytes = Vec::new();
        for ((kind, session, _), (at, total)) in totals {
            serde_json::to_writer(
                &mut bytes,
                &SessionEffortRecord {
                    kind,
                    session,
                    at,
                    event: SessionEffortEvent::Totals {
                        active_ms: total.active_ms,
                        from_user: total.from_user,
                        from_teammates: total.from_teammates,
                        to_teammates: total.to_teammates,
                    },
                },
            )?;
            bytes.push(b'\n');
        }
        super::super::provider_file::write_bytes_mode(&path, &bytes, super::history::FILE_MODE)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::WorkspaceId;

    #[test]
    fn append_after_a_torn_tail_preserves_complete_records_and_decodes_totals() {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        let date = Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .date();
        let path = paths.shared_session_effort(date);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{\"kind\":\"claude\",\"session\":\"old\",\"at\":\"2026-01-01T00:00:00Z\",\"event\":\"totals\",\"active_ms\":20,\"from_user\":1,\"from_teammates\":2,\"to_teammates\":3,\"future\":true}\nnot json\n{\"kind\":").unwrap();
        let appended = SessionEffortRecord {
            kind: AgentKind::new_unchecked("codex"),
            session: "new".into(),
            at: "2025-12-31T23:59:59Z".parse().unwrap(),
            event: SessionEffortEvent::Active { active_ms: 30 },
        };
        record(&paths, &appended).unwrap();
        let records = read_segment(&path);
        assert_eq!(
            records.len(),
            2,
            "only the malformed/torn records may be lost"
        );
        assert!(matches!(
            records[0].event,
            SessionEffortEvent::Totals {
                active_ms: 20,
                from_user: 1,
                from_teammates: 2,
                to_teammates: 3
            }
        ));
        assert_eq!(
            records[1], appended,
            "a replayed event lands in today's segment"
        );
    }

    fn segment_fixture(
        paths: &RuntimePaths,
        at: Timestamp,
        records: &[SessionEffortRecord],
    ) -> std::path::PathBuf {
        let path =
            paths.shared_session_effort(at.to_zoned_datetime(jiff::tz::TimeZone::UTC).date());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = Vec::new();
        for record in records {
            serde_json::to_writer(&mut bytes, record).unwrap();
            bytes.push(b'\n');
        }
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn segment_memo_reuses_closed_parses_and_reloads_only_changed_segments() {
        use std::sync::Arc;
        let dir = tempfile::tempdir().unwrap();
        let paths =
            RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        let now = Timestamp::from_second(1_750_000_000).unwrap();
        let old = now
            .checked_sub(jiff::SignedDuration::from_hours(240))
            .unwrap();
        let record = SessionEffortRecord {
            kind: AgentKind::new_unchecked("claude"),
            session: "session".into(),
            at: now,
            event: SessionEffortEvent::Active { active_ms: 10 },
        };
        let closed = segment_fixture(
            &paths,
            old,
            &[SessionEffortRecord {
                at: old,
                ..record.clone()
            }],
        );
        let current = segment_fixture(&paths, now, std::slice::from_ref(&record));
        let history = paths.spending_history.clone();
        let now_secs = now.as_second() as u64;
        let first = load(&history, now_secs);
        assert_eq!(first.len(), 2, "both retained segments must load");
        let second = load(&history, now_secs);
        assert!(Arc::ptr_eq(&first[0], &second[0]));
        assert!(Arc::ptr_eq(&first[1], &second[1]));
        let other_history = history.clone();
        let other_thread = std::thread::spawn(move || load(&other_history, now_secs))
            .join()
            .unwrap();
        assert!(
            Arc::ptr_eq(&first[0], &other_thread[0]),
            "a closed segment must share its parse across walking threads"
        );

        let changed = SessionEffortRecord {
            event: SessionEffortEvent::Active { active_ms: 20 },
            ..record.clone()
        };
        segment_fixture(&paths, now, std::slice::from_ref(&changed));
        std::fs::File::open(&current)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        let third = load(&history, now_secs);
        assert!(
            Arc::ptr_eq(&first[0], &third[0]),
            "closed segment must not reparse"
        );
        assert!(
            !Arc::ptr_eq(&first[1], &third[1]),
            "same-length mtime change must reparse"
        );
        assert_eq!(third[1][0], changed);

        segment_fixture(&paths, now, &[record, changed]);
        std::fs::File::open(&current)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        let fourth = load(&history, now_secs);
        assert!(Arc::ptr_eq(&third[0], &fourth[0]));
        assert!(
            !Arc::ptr_eq(&third[1], &fourth[1]),
            "a length change must reparse"
        );
        assert_eq!(fourth[1].len(), 2);
        std::fs::remove_file(closed).unwrap();
        assert_eq!(
            load(&history, now_secs).len(),
            1,
            "deleted segments are not loaded"
        );
    }

    #[test]
    fn compaction_preserves_effort_windows_sender_credit_and_young_segments() {
        use super::super::session_roles::{self, SessionRole, SessionRoleRecord};
        let dir = tempfile::tempdir().unwrap();
        let paths =
            RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        let now = Timestamp::from_second(1_750_000_000).unwrap();
        let now_secs = now.as_second() as u64;
        let old = now
            .checked_sub(jiff::SignedDuration::from_hours(240))
            .unwrap();
        let previous = old
            .checked_sub(jiff::SignedDuration::from_hours(24))
            .unwrap();
        for (kind, session) in [("claude", "receiver"), ("codex", "sender")] {
            session_roles::record(
                &paths,
                &SessionRoleRecord {
                    kind: AgentKind::new_unchecked(kind),
                    session: session.into(),
                    at: now,
                    role: SessionRole::Subagent {
                        profile: session.into(),
                        owner: None,
                    },
                },
            )
            .unwrap();
        }
        let record = SessionEffortRecord {
            kind: AgentKind::new_unchecked("claude"),
            session: "receiver".into(),
            at: old,
            event: SessionEffortEvent::Active { active_ms: 100 },
        };
        let old_path = segment_fixture(
            &paths,
            old,
            &[
                record.clone(),
                SessionEffortRecord {
                    at: old.checked_sub(jiff::SignedDuration::from_secs(1)).unwrap(),
                    event: SessionEffortEvent::FromUser,
                    ..record.clone()
                },
                SessionEffortRecord {
                    event: SessionEffortEvent::FromAgent {
                        sender_kind: Some(AgentKind::new_unchecked("codex")),
                        sender_session: Some("sender".into()),
                    },
                    ..record.clone()
                },
                SessionEffortRecord {
                    at: previous,
                    event: SessionEffortEvent::Totals {
                        active_ms: 50,
                        from_user: 2,
                        from_teammates: 3,
                        to_teammates: 4,
                    },
                    ..record.clone()
                },
            ],
        );
        let young = now
            .checked_sub(jiff::SignedDuration::from_hours(7 * 24))
            .unwrap();
        let young_path = segment_fixture(
            &paths,
            young,
            &[SessionEffortRecord {
                at: young,
                ..record.clone()
            }],
        );
        let expired = now
            .checked_sub(jiff::SignedDuration::from_hours(368 * 24))
            .unwrap();
        let expired_path = segment_fixture(
            &paths,
            expired,
            &[SessionEffortRecord {
                at: expired,
                ..record
            }],
        );
        let young_bytes = std::fs::read(&young_path).unwrap();
        let fold = || {
            let index = session_roles::load_history(&paths.spending_history, now_secs);
            super::super::tests::roll_up_history(
                &index,
                now_secs,
                &super::super::HeadlineSpec {
                    timezone: Some("UTC".into()),
                    ..Default::default()
                },
            )
            .roles
        };
        let before = serde_json::to_value(fold()).unwrap();
        let hold = super::super::history::try_maintain(&paths.spending_history)
            .unwrap()
            .unwrap();
        maintain(&hold, now_secs).unwrap();
        let compacted = read_segment(&old_path);
        assert!(
            compacted
                .iter()
                .all(|row| matches!(row.event, SessionEffortEvent::Totals { .. })),
            "old segments must contain only totals"
        );
        assert_eq!(
            compacted.len(),
            3,
            "provider/session/UTC-day grouping includes sender credit"
        );
        assert_eq!(
            compacted
                .iter()
                .find(|row| row.session.as_str() == "sender")
                .unwrap()
                .event,
            SessionEffortEvent::Totals {
                active_ms: 0,
                from_user: 0,
                from_teammates: 0,
                to_teammates: 1
            }
        );
        let after = serde_json::to_value(fold()).unwrap();
        assert_eq!(
            after["subagents"], before["subagents"],
            "compaction preserves every effort window"
        );
        assert_eq!(
            after["subagents"]["receiver"]["effort"]["year"]["active_ms"],
            250
        );
        assert_eq!(
            std::fs::read(&young_path).unwrap(),
            young_bytes,
            "young segments stay byte-exact"
        );
        assert!(
            !expired_path.exists(),
            "segments past retention must be pruned"
        );
        let bytes = std::fs::read(&old_path).unwrap();
        let modified = std::fs::metadata(&old_path).unwrap().modified().unwrap();
        maintain(&hold, now_secs).unwrap();
        assert_eq!(std::fs::read(&old_path).unwrap(), bytes);
        assert_eq!(
            std::fs::metadata(&old_path).unwrap().modified().unwrap(),
            modified,
            "a second compaction is a no-op"
        );
    }

    #[test]
    fn retention_boundary_and_future_segments_match_load_and_maintain() {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        let now: Timestamp = "2026-06-01T00:00:00Z".parse().unwrap();
        let now_secs = now.as_second() as u64;
        let record_for = |at: &str, session: &str| SessionEffortRecord {
            kind: AgentKind::new_unchecked("claude"),
            session: session.into(),
            at: at.parse().unwrap(),
            event: SessionEffortEvent::Active { active_ms: 10 },
        };
        let at_cutoff = segment_fixture(
            &paths,
            "2025-05-30T12:00:00Z".parse().unwrap(),
            &[record_for("2025-05-30T12:00:00Z", "at-cutoff")],
        );
        let next_day = segment_fixture(
            &paths,
            "2025-05-31T12:00:00Z".parse().unwrap(),
            &[record_for("2025-05-31T12:00:00Z", "next-day")],
        );
        let future = segment_fixture(
            &paths,
            "2026-06-02T12:00:00Z".parse().unwrap(),
            &[record_for("2026-06-02T12:00:00Z", "future")],
        );

        let loaded_sessions = || {
            load(&paths.spending_history, now_secs)
                .into_iter()
                .flat_map(|records| {
                    records
                        .iter()
                        .map(|record| record.session.as_str().to_owned())
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            loaded_sessions(),
            vec!["next-day".to_owned()],
            "only the segment after the 366-day cutoff may load"
        );

        let hold = super::super::history::try_maintain(&paths.spending_history)
            .unwrap()
            .unwrap();
        maintain(&hold, now_secs).unwrap();

        assert!(
            !at_cutoff.exists(),
            "segment ending exactly at the 366-day cutoff must be removed"
        );
        assert!(
            next_day.exists(),
            "segment on the day after the cutoff must stay"
        );
        assert!(future.exists(), "future-dated segment must not be removed");
        assert_eq!(loaded_sessions(), vec!["next-day".to_owned()]);
    }

    #[test]
    fn fold_omits_zero_role_entries_for_records_before_year_window_or_without_credit() {
        use super::super::session_roles::{self, SessionRole, SessionRoleRecord};
        let dir = tempfile::tempdir().unwrap();
        let paths =
            RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        let now: Timestamp = "2026-06-01T12:00:00Z".parse().unwrap();
        let now_secs = now.as_second() as u64;
        let window_starts = super::super::WindowStarts::new(now_secs, "UTC");
        let stale = Timestamp::from_second((window_starts.year - 1) as i64).unwrap();
        let year_start = Timestamp::from_second(window_starts.year as i64).unwrap();
        assert!(aggregate::within_widest_window(
            stale.as_second() as u64,
            now_secs
        ));

        let kind = AgentKind::new_unchecked("claude");
        for (session, profile) in [
            ("stale-only", "stale"),
            ("zero-only", "zero"),
            ("year-start", "boundary"),
        ] {
            session_roles::record(
                &paths,
                &SessionRoleRecord {
                    kind: kind.clone(),
                    session: session.into(),
                    at: now,
                    role: SessionRole::Subagent {
                        profile: profile.into(),
                        owner: None,
                    },
                },
            )
            .unwrap();
        }
        segment_fixture(
            &paths,
            stale,
            &[SessionEffortRecord {
                kind: kind.clone(),
                session: "stale-only".into(),
                at: stale,
                event: SessionEffortEvent::Active { active_ms: 500 },
            }],
        );
        segment_fixture(
            &paths,
            year_start,
            &[SessionEffortRecord {
                kind: kind.clone(),
                session: "year-start".into(),
                at: year_start,
                event: SessionEffortEvent::Active { active_ms: 42 },
            }],
        );
        segment_fixture(
            &paths,
            now,
            &[SessionEffortRecord {
                kind,
                session: "zero-only".into(),
                at: now,
                event: SessionEffortEvent::Active { active_ms: 0 },
            }],
        );

        let index = session_roles::load_history(&paths.spending_history, now_secs);
        let roles = super::super::tests::roll_up_history(
            &index,
            now_secs,
            &super::super::HeadlineSpec {
                timezone: Some("UTC".into()),
                ..Default::default()
            },
        )
        .roles;

        assert_eq!(roles.effort_since_secs, Some(window_starts.year - 1));
        assert!(
            !roles.subagents.contains_key("stale"),
            "effort before window_starts.year must not create an all-zero role entry"
        );
        assert!(
            !roles.subagents.contains_key("zero"),
            "zero-credit effort must not create an all-zero role entry"
        );
        assert_eq!(roles.subagents["boundary"].effort.year.active_ms, 42);
    }
}
