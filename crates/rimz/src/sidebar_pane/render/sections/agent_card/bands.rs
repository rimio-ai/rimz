//! The working/finished split and the paging rule of a delegation section. Every working
//! entry lists unpaged: a subagent of the current round without a verdict (a stalled one
//! and one parked on background work included) in spawn order, a launched entry still
//! working or starting in launch order, and a booking not finished in its draw order. The
//! current round's finished subagents and launched entries follow, newest finish first, up
//! to [`PAGE_SIZE`] unasked. Every other finished entry (the round's overflow, earlier
//! rounds, and finished bookings) sits behind the section's `▸ +N done` line, and each
//! activation lists [`PAGE_SIZE`] more, newest finish first across the groups, ties kept in
//! group order; with the current round empty, the open section lists the pile's first
//! [`PAGE_SIZE`] unasked.

use jiff::Timestamp;

use crate::store::snapshot::{SidebarBooking, SidebarLaunched, SidebarSubAgent};

use super::sub_agent_finished;

/// The finished entries one page of the section shows (and the unasked cap for the current
/// round's finished entries).
const PAGE_SIZE: usize = 10;

/// A finished entry of a delegation section.
pub(super) enum Finished<'a> {
    SubAgent(&'a SidebarSubAgent),
    Launched(&'a SidebarLaunched),
    Booking(&'a SidebarBooking),
}

impl Finished<'_> {
    /// When the entry finished, `None` for one finished with no finish stamp yet: a
    /// subagent's verdict instant, else its rest instant, else its last activity; a
    /// launched entry's rest instant (or close when closed without resting, `finished_at`);
    /// and a booking's end stamp.
    fn finished_at(&self) -> Option<Timestamp> {
        match self {
            Self::SubAgent(child) => Some(
                child
                    .finished_at
                    .or(child.rested_at)
                    .unwrap_or(child.last_activity),
            ),
            Self::Launched(launched) => launched.finished_at,
            Self::Booking(booking) => super::bookings::fire(booking)?.ended_at,
        }
    }
}

pub(super) struct DelegationEntries<'a> {
    /// The working subagents (current round without a verdict, stalled and parked
    /// included), in the projection's spawn order.
    pub(super) children: Vec<&'a SidebarSubAgent>,
    /// The working or starting launched entries, in launch order.
    pub(super) launched: Vec<&'a SidebarLaunched>,
    /// The unfinished bookings, in the card's draw order.
    pub(super) bookings: Vec<&'a SidebarBooking>,
    /// The current round's first [`PAGE_SIZE`] finished entries unasked, then any
    /// paged finished entries from the done pile, each group newest finish first.
    pub(super) shown: Vec<Finished<'a>>,
    /// The finished entries behind the section's pager line.
    pub(super) hidden: usize,
}

pub(super) fn finished_child(child: &SidebarSubAgent) -> bool {
    child.prior_turn || sub_agent_finished(child)
}

/// Which of a card's `children`, `launched` and `bookings` hold a finished entry, in that
/// order.
pub(super) fn finished_kinds(
    children: &[SidebarSubAgent],
    launched: &[SidebarLaunched],
    bookings: &[SidebarBooking],
) -> [bool; 3] {
    [
        children.iter().any(finished_child),
        launched.iter().any(SidebarLaunched::is_finished),
        bookings.iter().any(SidebarBooking::is_finished),
    ]
}

/// Whether a card's `children`, `launched` or `bookings` hold a finished entry.
pub(super) fn has_finished(
    children: &[SidebarSubAgent],
    launched: &[SidebarLaunched],
    bookings: &[SidebarBooking],
) -> bool {
    finished_kinds(children, launched, bookings).contains(&true)
}

/// How many of a card's `children`, `launched` and `bookings` are finished: the done
/// pile [`delegation_entries`] pages, counted without collecting or sorting it.
pub(super) fn finished_count(
    children: &[SidebarSubAgent],
    launched: &[SidebarLaunched],
    bookings: &[SidebarBooking],
) -> usize {
    children
        .iter()
        .filter(|child| finished_child(child))
        .count()
        + launched
            .iter()
            .filter(|launched| launched.is_finished())
            .count()
        + bookings
            .iter()
            .filter(|booking| booking.is_finished())
            .count()
}

/// Whether a card's `children`, `launched` or `bookings` hold an entry of the current
/// round: any current-round subagent or launched entry, or any unfinished booking.
pub(super) fn has_current_round(
    children: &[SidebarSubAgent],
    launched: &[SidebarLaunched],
    bookings: &[SidebarBooking],
) -> bool {
    children.iter().any(|child| !child.prior_turn)
        || launched.iter().any(|launched| !launched.prior_turn)
        || bookings.iter().any(|booking| !booking.is_finished())
}

fn sort_newest_first(entries: &mut [Finished<'_>]) {
    entries.sort_by_key(|entry| {
        let at = entry.finished_at();
        std::cmp::Reverse((at.is_none(), at))
    });
}

/// A card's delegation entries over its `children`, `launched` and `bookings`, with the
/// current round's first [`PAGE_SIZE`] finished entries unasked and `pages` pages of the
/// remaining finished entries shown.
pub(super) fn delegation_entries<'a>(
    children: &'a [SidebarSubAgent],
    launched: &'a [SidebarLaunched],
    bookings: &'a [SidebarBooking],
    pages: usize,
) -> DelegationEntries<'a> {
    let (finished_children, children): (Vec<_>, Vec<_>) =
        children.iter().partition(|child| finished_child(child));
    let (finished_launched, launched): (Vec<_>, Vec<_>) =
        launched.iter().partition(|launched| launched.is_finished());
    let (finished_bookings, bookings): (Vec<_>, Vec<_>) =
        bookings.iter().partition(|booking| booking.is_finished());
    let (round_children, prior_children): (Vec<_>, Vec<_>) = finished_children
        .into_iter()
        .partition(|child| !child.prior_turn);
    let (round_launched, prior_launched): (Vec<_>, Vec<_>) = finished_launched
        .into_iter()
        .partition(|launched| !launched.prior_turn);
    let mut round_finished: Vec<Finished<'_>> = round_children
        .into_iter()
        .map(Finished::SubAgent)
        .chain(round_launched.into_iter().map(Finished::Launched))
        .collect();
    sort_newest_first(&mut round_finished);
    let unasked = round_finished.len().min(PAGE_SIZE);
    let mut rest = round_finished.split_off(unasked);
    rest.extend(
        prior_children
            .into_iter()
            .map(Finished::SubAgent)
            .chain(prior_launched.into_iter().map(Finished::Launched))
            .chain(finished_bookings.into_iter().map(Finished::Booking)),
    );
    let paged = rest.len().min(pages.saturating_mul(PAGE_SIZE));
    let hidden = rest.len() - paged;
    if paged > 0 {
        sort_newest_first(&mut rest);
    }
    rest.truncate(paged);
    round_finished.extend(rest);
    DelegationEntries {
        children,
        launched,
        bookings,
        shown: round_finished,
        hidden,
    }
}

#[cfg(test)]
mod tests {
    use crate::agents::AgentStatus;
    use jiff::{SignedDuration, Timestamp};

    use super::*;

    fn now() -> Timestamp {
        Timestamp::UNIX_EPOCH + SignedDuration::from_hours(1)
    }

    fn child(id: &str, status: AgentStatus, landed_secs_ago: i64) -> SidebarSubAgent {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "kind": "claude",
            "name": id,
            "status": status,
            "last_activity": now() - SignedDuration::from_secs(landed_secs_ago),
        }))
        .expect("minimal subagent")
    }

    /// A booking whose fire ended `ended_secs_ago` (no end stamp when `None`), finished
    /// when `finished`.
    fn booking(task: &str, ended_secs_ago: Option<i64>, finished: bool) -> SidebarBooking {
        serde_json::from_value(serde_json::json!({
            "task": task,
            "starts": {"kind": "profile", "name": "coder"},
            "band": "fired",
            "state": {
                "state": "fired",
                "at": now() - SignedDuration::from_hours(1),
                "ended_at": ended_secs_ago.map(|ago| now() - SignedDuration::from_secs(ago)),
                "pr": {"pr": "unread"},
                "finished": finished,
            },
        }))
        .expect("minimal booking")
    }

    fn ids(children: &[&SidebarSubAgent]) -> Vec<String> {
        children.iter().map(|child| child.id.clone()).collect()
    }

    fn shown(entries: &DelegationEntries<'_>) -> Vec<String> {
        entries
            .shown
            .iter()
            .map(|entry| match entry {
                Finished::SubAgent(child) => child.id.clone(),
                Finished::Launched(launched) => launched.launches[0].clone(),
                Finished::Booking(booking) => booking.task.clone(),
            })
            .collect()
    }

    fn roster() -> Vec<SidebarSubAgent> {
        vec![
            child("a", AgentStatus::Success, 1_200),
            child("b", AgentStatus::Running, 30),
            child("c", AgentStatus::Failed, 60),
            child("d", AgentStatus::Waiting, 5),
            child("e", AgentStatus::Success, 300),
            child("f", AgentStatus::Success, 120),
        ]
    }

    #[test]
    fn finish_order_reads_finished_at_before_later_activity() {
        let mut wire = serde_json::to_value(child("early", AgentStatus::Success, 0)).unwrap();
        wire["finished_at"] = serde_json::json!(now() - SignedDuration::from_secs(1_200));
        let children = vec![
            serde_json::from_value(wire).unwrap(),
            child("later", AgentStatus::Success, 60),
        ];
        let entries = delegation_entries(&children, &[], &[], 1);
        assert_eq!(shown(&entries), ["later", "early"]);
        assert_eq!(entries.hidden, 0);
    }

    #[test]
    fn a_stalled_child_stays_working_however_old() {
        let stalled = child("silent", AgentStatus::Failed, 86_400);
        let mut wire = serde_json::to_value(stalled).unwrap();
        wire["stalled"] = serde_json::json!(true);
        let children = vec![
            serde_json::from_value(wire).unwrap(),
            child("failed", AgentStatus::Failed, 86_400),
        ];
        let entries = delegation_entries(&children, &[], &[], 0);
        assert_eq!(ids(&entries.children), ["silent"]);
        assert_eq!(shown(&entries), ["failed"]);
        assert_eq!(entries.hidden, 0);
    }

    #[test]
    fn working_children_keep_spawn_order_and_round_finished_list_newest_first() {
        let children = roster();
        let entries = delegation_entries(&children, &[], &[], 0);
        assert_eq!(ids(&entries.children), ["b", "d"]);
        assert_eq!(shown(&entries), ["c", "f", "e", "a"]);
        assert_eq!(entries.hidden, 0);
    }

    #[test]
    fn each_page_shows_ten_more_newest_first_and_working_entries_are_never_paged() {
        let mut children: Vec<_> = (0..22)
            .map(|index| child(&format!("f{index}"), AgentStatus::Success, index * 60))
            .collect();
        children.extend((0..12).map(|index| child(&format!("r{index}"), AgentStatus::Running, 0)));
        for (pages, listed, hidden) in [(0, 10, 12), (1, 20, 2), (2, 22, 0), (9, 22, 0)] {
            let entries = delegation_entries(&children, &[], &[], pages);
            assert_eq!(entries.children.len(), 12, "{pages} pages");
            assert_eq!(entries.shown.len(), listed, "{pages} pages");
            assert_eq!(entries.hidden, hidden, "{pages} pages");
        }
        let one = delegation_entries(&children, &[], &[], 1);
        let expected: Vec<String> = (0..20).map(|index| format!("f{index}")).collect();
        assert_eq!(shown(&one), expected);
    }

    #[test]
    fn a_prior_turn_child_is_finished_whatever_its_status_and_sorts_by_its_rest() {
        let mut idle = serde_json::to_value(child("idle", AgentStatus::Idle, 0)).unwrap();
        idle["prior_turn"] = serde_json::json!(true);
        idle["rested_at"] = serde_json::json!(now() - SignedDuration::from_secs(900));
        let children = vec![
            serde_json::from_value(idle).unwrap(),
            child("landed", AgentStatus::Success, 600),
        ];
        let entries = delegation_entries(&children, &[], &[], 1);
        assert!(entries.children.is_empty());
        assert_eq!(shown(&entries), ["landed", "idle"]);
    }

    #[test]
    fn finished_bookings_interleave_in_the_pile_by_end_and_an_unstamped_end_reads_newest() {
        let prior = |id: &str, secs: i64| -> SidebarSubAgent {
            let mut wire = serde_json::to_value(child(id, AgentStatus::Success, secs)).unwrap();
            wire["prior_turn"] = serde_json::json!(true);
            serde_json::from_value(wire).unwrap()
        };
        let children = vec![prior("sub-old", 900), prior("sub-tie", 300)];
        let bookings = vec![
            booking("open", Some(60), false),
            booking("tie", Some(300), true),
            booking("unstamped", None, true),
            booking("newer", Some(120), true),
        ];
        let entries = delegation_entries(&children, &[], &bookings, 1);
        assert_eq!(
            entries
                .bookings
                .iter()
                .map(|booking| booking.task.as_str())
                .collect::<Vec<_>>(),
            ["open"]
        );
        // On a tie the subagent, earlier in group order, comes first.
        assert_eq!(
            shown(&entries),
            ["unstamped", "newer", "sub-tie", "tie", "sub-old"]
        );
        assert!(has_finished(&[], &[], &bookings));
        assert!(!has_finished(&[], &[], &bookings[..1]));
    }

    /// A finished launched entry sorts by its `finished_at`, between a subagent and a
    /// booking on a tie; a working one lists in the working band.
    #[test]
    fn finished_launched_entries_interleave_by_end_between_subagents_and_bookings() {
        let launched = |launch: &str, ended_secs_ago: Option<i64>| -> SidebarLaunched {
            serde_json::from_value(serde_json::json!({
                "starts": {"kind": "profile", "name": "coder"},
                "launches": [launch],
                "at": now() - SignedDuration::from_hours(1),
                "finished_at": ended_secs_ago.map(|ago| now() - SignedDuration::from_secs(ago)),
                "pr": {"pr": "unread"},
            }))
            .expect("minimal launched entry")
        };
        let mut running = launched("running", None);
        running.live = Some(
            serde_json::from_value(serde_json::json!({"status": "running"}))
                .expect("minimal live launch"),
        );
        let children = vec![child("sub-tie", AgentStatus::Success, 300)];
        let entries_launched = vec![
            launched("newest", Some(60)),
            running,
            launched("tie", Some(300)),
        ];
        let bookings = vec![booking("booked-tie", Some(300), true)];
        let entries = delegation_entries(&children, &entries_launched, &bookings, 1);
        assert_eq!(
            entries
                .launched
                .iter()
                .map(|launched| launched.launches[0].as_str())
                .collect::<Vec<_>>(),
            ["running"]
        );
        assert_eq!(shown(&entries), ["newest", "sub-tie", "tie", "booked-tie"]);
        assert!(has_finished(&[], &entries_launched, &[]));
        assert!(!has_finished(&[], &entries_launched[1..2], &[]));
    }

    #[test]
    fn a_child_that_finishes_moves_to_the_top_of_finished_and_nothing_else_moves() {
        let mut children = roster();
        let before = delegation_entries(&children, &[], &[], 1);
        let (before_children, before_shown) = (ids(&before.children), shown(&before));
        children[1] = child("b", AgentStatus::Success, 0);
        let after = delegation_entries(&children, &[], &[], 2);
        assert_eq!(
            ids(&after.children),
            before_children
                .into_iter()
                .filter(|id| id != "b")
                .collect::<Vec<_>>()
        );
        assert_eq!(shown(&after)[0], "b");
        assert_eq!(shown(&after)[1..], before_shown[..]);
    }

    #[test]
    fn a_parked_child_stays_working_above_the_finished_pages() {
        let mut parked = child("parked", AgentStatus::Success, 1_200);
        parked.phase = crate::agents::TurnPhase::Parked;
        let mut children: Vec<_> = (0..12)
            .map(|index| child(&format!("f{index}"), AgentStatus::Success, index * 60))
            .collect();
        children.push(parked);
        let entries = delegation_entries(&children, &[], &[], 0);
        assert_eq!(ids(&entries.children), ["parked"]);
        assert_eq!(
            shown(&entries),
            ["f0", "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9"]
        );
        assert_eq!(entries.hidden, 2);
    }

    #[test]
    fn round_finished_lists_first_ten_unasked_and_pages_overflow_earlier_and_bookings_ten_at_a_time()
     {
        let launched = |launch: &str, ended_secs_ago: i64, prior_turn: bool| -> SidebarLaunched {
            serde_json::from_value(serde_json::json!({
                "starts": {"kind": "profile", "name": "coder"},
                "launches": [launch],
                "at": now() - SignedDuration::from_hours(2),
                "finished_at": now() - SignedDuration::from_secs(ended_secs_ago),
                "prior_turn": prior_turn,
                "pr": {"pr": "unread"},
            }))
            .expect("minimal launched entry")
        };
        let prior_child = |id: &str, landed_secs_ago: i64| -> SidebarSubAgent {
            let mut wire = serde_json::to_value(child(id, AgentStatus::Success, landed_secs_ago))
                .expect("child wire");
            wire["prior_turn"] = serde_json::json!(true);
            serde_json::from_value(wire).expect("prior child")
        };
        // 1 working child, 7 current-round finished children, 5 current-round finished
        // launched (12 current-round finished total -> 10 unasked, 2 overflow), plus 5
        // earlier-round children, 4 earlier-round launched, and 3 finished bookings (14
        // hidden at pages=0).
        let mut children = vec![child("run", AgentStatus::Running, 0)];
        for i in 0..7 {
            children.push(child(
                &format!("rc{i}"),
                AgentStatus::Success,
                (i * 2 + 1) * 10,
            ));
        }
        for i in 0..5 {
            children.push(prior_child(&format!("pc{i}"), 1_000 + i * 10));
        }
        let mut launched_rows = Vec::new();
        for i in 0..5 {
            launched_rows.push(launched(&format!("rl{i}"), (i * 2 + 2) * 10, false));
        }
        for i in 0..4 {
            launched_rows.push(launched(&format!("pl{i}"), 2_000 + i * 10, true));
        }
        let bookings = vec![
            booking("bk0", Some(500), true),
            booking("bk1", Some(1_500), true),
            booking("bk2", Some(2_500), true),
        ];

        let p0 = delegation_entries(&children, &launched_rows, &bookings, 0);
        assert_eq!(ids(&p0.children), ["run"]);
        // First 10 of the current round's 12 finished entries, newest finish first:
        // 10(rc0), 20(rl0), 30(rc1), 40(rl1), 50(rc2), 60(rl2), 70(rc3), 80(rl3), 90(rc4), 100(rl4).
        // Overflow: 110(rc5), 130(rc6).
        assert_eq!(
            shown(&p0),
            [
                "rc0", "rl0", "rc1", "rl1", "rc2", "rl2", "rc3", "rl3", "rc4", "rl4"
            ]
        );
        assert_eq!(
            p0.hidden, 14,
            "2 overflow + 9 earlier + 3 finished bookings"
        );

        let p1 = delegation_entries(&children, &launched_rows, &bookings, 1);
        assert_eq!(p1.shown.len(), 20, "10 unasked + 10 from first activation");
        assert_eq!(p1.hidden, 4);
        assert_eq!(
            shown(&p1)[10..],
            [
                "rc5", "rc6", "bk0", "pc0", "pc1", "pc2", "pc3", "pc4", "bk1", "pl0"
            ]
        );

        let p2 = delegation_entries(&children, &launched_rows, &bookings, 2);
        assert_eq!(p2.shown.len(), 24);
        assert_eq!(p2.hidden, 0);
        assert_eq!(shown(&p2)[20..], ["pl1", "pl2", "pl3", "bk2"]);
    }
}
