use std::collections::BTreeMap;

use jiff::Timestamp;

use crate::agents::{AgentState, ParkDemotion};
use crate::ids::{AgentKind, AgentSessionId};
use crate::store::snapshot::row::SidebarRow;

use super::layout::{
    GroupEntry, GroupResolver, compare_groups, group_branch_label, sort_rows, status_counts,
};
use super::score;
use super::{
    SidebarPlace, SidebarSnapshot, SidebarWorktreeGroup, SidebarWorktreeKind, cohort_team,
};

mod forks;
mod status;
mod subagents;

#[cfg(test)]
pub(in crate::store::snapshot) use subagents::{attach_sub_agents, sub_agent_from_state};

type AgentKey = (AgentKind, AgentSessionId);

struct AgentProjectionIndex<'a> {
    agents: &'a [AgentState],
    roots: BTreeMap<AgentKey, &'a AgentState>,
    launched: BTreeMap<AgentKey, &'a AgentState>,
    children: BTreeMap<AgentKey, Vec<&'a AgentState>>,
}

impl<'a> AgentProjectionIndex<'a> {
    fn new(agents: &'a [AgentState], rows: &[SidebarRow]) -> Self {
        let mut roots = BTreeMap::new();
        let mut launched = BTreeMap::new();
        let mut children: BTreeMap<AgentKey, Vec<&AgentState>> = BTreeMap::new();
        for agent in agents
            .iter()
            .filter(|agent| agent.parent_agent_id.is_none())
        {
            roots
                .entry((agent.kind.clone(), agent.agent_id.clone()))
                .or_insert(agent);
        }
        let rendered_parents = rows
            .iter()
            .filter(|row| row.is_agent())
            .filter_map(|row| {
                roots
                    .get(&(
                        AgentKind::new_unchecked(row.name.clone()),
                        AgentSessionId::from(row.id.as_str()),
                    ))
                    .copied()
            })
            .collect::<Vec<_>>();
        for agent in agents {
            if let Some(parent_id) = &agent.parent_agent_id {
                let raw_key = (
                    agent
                        .parent_agent_kind
                        .clone()
                        .unwrap_or_else(|| agent.kind.clone()),
                    parent_id.clone(),
                );
                if agent.is_launched_child() {
                    launched
                        .entry((agent.kind.clone(), agent.agent_id.clone()))
                        .or_insert(agent);
                }
                let parent_key = if agent.is_launched_child() {
                    rendered_parents
                        .iter()
                        .find(|parent| agent.parent_is(parent))
                        .map(|parent| (parent.kind.clone(), parent.agent_id.clone()))
                        .unwrap_or(raw_key)
                } else {
                    raw_key
                };
                children.entry(parent_key).or_default().push(agent);
            }
        }
        Self {
            agents,
            roots,
            launched,
            children,
        }
    }

    fn agents(&self) -> &'a [AgentState] {
        self.agents
    }

    fn root(&self, key: &AgentKey) -> Option<&'a AgentState> {
        self.roots.get(key).copied()
    }

    /// The launched child behind `key`, for a child rendered as its own row.
    fn launched(&self, key: &AgentKey) -> Option<&'a AgentState> {
        self.launched.get(key).copied()
    }

    fn children(&self) -> impl Iterator<Item = (&AgentKey, &[&'a AgentState])> {
        self.children
            .iter()
            .map(|(key, children)| (key, children.as_slice()))
    }
}

type GroupSeed = (
    String,
    SidebarWorktreeKind,
    bool,
    Vec<SidebarRow>,
    Option<SidebarPlace>,
);

/// What the sidebar groups a row by.
fn row_entry(row: &SidebarRow) -> GroupEntry<'_> {
    GroupEntry {
        lane: row.lane.as_ref(),
        path: row.lane_path(),
        branch: row.worktree_branch.as_deref(),
    }
}

/// The per-machine attention timing windows the row fold reads, bundled so the
/// fold entry point stays under the argument cap and the knobs travel
/// together from the config that owns them.
#[derive(Clone, Copy)]
pub(super) struct AttentionWindows {
    /// Silent-`running` → actionable `!` projection window (`stalled_after_secs`).
    pub stalled_after_secs: u32,
    /// Unfinished resting team stage → actionable `!` projection window
    /// (`stage_stalled_after_secs`).
    pub stage_stalled_after_secs: u32,
    /// Running turn with no model request → actionable `?` window (`no_request_after_secs`).
    pub no_request_after_secs: u32,
    /// Identical-tool run length that projects a running row to `!`.
    pub tool_repeat_attention_after: u32,
    /// No-activity → inactive-sink window (`inactive_after_secs`).
    pub inactive_after_secs: u32,
    /// No-activity → archive-sink window (`archive_after_secs`).
    pub archive_after_secs: u32,
}

impl AttentionWindows {
    pub(super) fn from_config(config: &crate::config::AttentionConfig) -> Self {
        let inactive_after_secs = config.inactive_after_secs.get();
        // `archive_after_secs` is a display knob. A value at or below the
        // inactive window is interpreted as "just after inactive" instead of
        // rejecting the config at startup.
        let archive_after_secs = config
            .archive_after_secs
            .get()
            .max(inactive_after_secs.saturating_add(1));
        Self {
            stalled_after_secs: config.stalled_after_secs.get(),
            stage_stalled_after_secs: config.stage_stalled_after_secs.get(),
            no_request_after_secs: config.no_request_after_secs.get(),
            tool_repeat_attention_after: config.tool_repeat_attention_after.get(),
            inactive_after_secs,
            archive_after_secs,
        }
    }
}

impl SidebarSnapshot {
    pub(super) fn build_worktree_groups(
        &self,
        mut rows: Vec<SidebarRow>,
        demotion: &ParkDemotion,
        workflows: &[super::SidebarWorkflow],
        open_pr_roots: &[String],
    ) -> Vec<SidebarWorktreeGroup> {
        let now = self.now;
        let windows = AttentionWindows::from_config(&self.attention);
        let agent_index = AgentProjectionIndex::new(&self.agents, &rows);
        // Nest each subagent under its parent root row before grouping. This is the
        // one chokepoint every live (`rows_from_admitted_panes`) card flows through, so
        // nesting behaves identically for process, agent, and attention rows.
        let delegated = subagents::attach_sub_agents_indexed(
            &mut rows,
            &agent_index,
            |child| self.live_agent_pane(&child.kind, &child.agent_id),
            now,
            demotion,
            windows.stalled_after_secs,
            windows.no_request_after_secs,
        );
        // Same-pane conversations keep separate durable projections, so fold the
        // hidden roots' clocks onto whichever one currently owns the pane. A fork
        // is the same conversation to whoever prompts the pane next, so this runs
        // first and its clock counts as the row's own.
        forks::fold_same_pane_activity_onto_bound_row(&mut rows, &self.agents);
        // A delegating parent's work is its children's, so their activity advances
        // the parent row's displayed clock before the stall check reads it. The
        // clock it replaces stays on the card for the cache-age pin.
        subagents::fold_child_activity_onto_parents(&mut rows);
        // Project the displayed status now that each row knows its subagents and
        // the full agent set is in hand.
        status::project_display_status(
            &mut rows,
            &agent_index,
            demotion,
            &delegated.parks,
            &delegated.waits,
            now,
            windows.stalled_after_secs,
            windows.no_request_after_secs,
            windows.tool_repeat_attention_after,
        );
        stamp_attention(&mut rows, now, windows);

        let resolver = GroupResolver::new(self, rows.iter().map(row_entry));

        let mut by_group: BTreeMap<String, GroupSeed> = BTreeMap::new();
        for row in rows {
            let identity = resolver.resolve(row_entry(&row));
            by_group
                .entry(identity.key)
                .and_modify(|(_, _, _, rows, _)| rows.push(row.clone()))
                .or_insert_with(|| {
                    (
                        identity.label,
                        identity.kind,
                        identity.root_lane,
                        vec![row],
                        identity.place,
                    )
                });
        }

        let mut runs_by_group = BTreeMap::<_, Vec<super::SidebarWorkflow>>::new();
        for run in workflows {
            let identity = resolver.resolve(GroupEntry {
                lane: None,
                path: Some(&run.scope_path),
                branch: None,
            });
            if identity.kind == SidebarWorktreeKind::External {
                continue;
            }
            let key = identity.key;
            runs_by_group
                .entry(key.clone())
                .or_default()
                .push(run.clone());
            by_group.entry(key).or_insert_with(|| {
                (
                    identity.label,
                    identity.kind,
                    identity.root_lane,
                    Vec::new(),
                    identity.place,
                )
            });
        }

        // An open pull request holds its listed worktree's group without rows.
        for root in open_pr_roots {
            let identity = resolver.resolve(GroupEntry {
                lane: None,
                path: Some(root),
                branch: None,
            });
            if identity.root_lane || identity.kind == SidebarWorktreeKind::External {
                continue;
            }
            by_group.entry(identity.key).or_insert_with(|| {
                (
                    identity.label,
                    identity.kind,
                    identity.root_lane,
                    Vec::new(),
                    identity.place,
                )
            });
        }

        let mut groups = by_group
            .into_iter()
            .map(|(key, (label, kind, root_lane, mut rows, place))| {
                sort_rows(&mut rows);
                let branch = group_branch_label(
                    kind,
                    place.as_ref(),
                    rows.iter().map(|row| row.worktree_branch.as_deref()),
                );
                let status_counts = status_counts(&rows);
                let team = cohort_team(
                    rows.iter()
                        .map(|row| row.as_agent().and_then(|agent| agent.team.as_deref())),
                )
                .map(ToOwned::to_owned);
                SidebarWorktreeGroup {
                    stalled_since: None,
                    pr_stack: Default::default(),
                    workflows: runs_by_group
                        .remove(&key)
                        .map(|mut runs| {
                            runs.sort_by_key(|run| run.created_at);
                            runs
                        })
                        .unwrap_or_default(),
                    key,
                    label,
                    label_qualifier: None,
                    branch,
                    kind,
                    team,
                    cohort_effort: None,
                    pipeline: None,
                    status_counts,
                    rows: rows.into(),
                    diff_added: None,
                    diff_removed: None,
                    commits_ahead: None,
                    commits_behind: None,
                    trunk: None,
                    place,
                    root_lane,
                    inactive: None,
                    clean: None,
                    landed: None,
                    trunk_sync: None,
                    pr_state: None,
                    pr_queue: None,
                    pr_conflicting: false,
                    ci: None,
                    pr_number: None,
                    pr_url: None,
                }
            })
            .collect::<Vec<_>>();
        groups.sort_by(compare_groups);
        groups
    }
}

/// Stamp attention ranking facts: no-activity age drives the inactive sink, the
/// archive sink, and the fixed-point score every later presentation sort reads.
/// Enrichment later ages process rows from their pane slot's active instant.
/// Both boundaries are strict (`>`), so the configured second is the last
/// member of the previous band.
pub(super) fn stamp_attention(rows: &mut [SidebarRow], now: Timestamp, windows: AttentionWindows) {
    for row in rows {
        let age_secs = score::age_secs(now, row.last_activity);
        (row.inactive, row.archived, row.attention_score) =
            score::attention_facts(row.attention_status(), age_secs, windows);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentStatus;
    use crate::config::AttentionConfig;
    use crate::store::snapshot::row::{AgentCard, ProcessCard, RowCard};
    use std::num::NonZeroU32;

    fn now() -> Timestamp {
        Timestamp::from_second(1_750_000_000).expect("fixed test instant is valid")
    }

    /// An idle agent row whose only activity was `age_secs` before `now`.
    fn row_aged(age_secs: i64) -> SidebarRow {
        SidebarRow {
            checkout: None,
            id: "r".into(),
            name: "r".into(),
            pane: None,
            worktree_path: None,
            worktree_branch: None,
            channel: None,
            lane: None,
            unread: false,
            inactive: false,
            archived: false,
            attention_score: 0,
            attention_at_ms: None,
            last_activity: now() - std::time::Duration::from_secs(age_secs as u64),
            card: RowCard::Agent(std::sync::Arc::new(AgentCard {
                status: AgentStatus::Idle,
                ..Default::default()
            })),
        }
    }

    #[test]
    fn inactive_window_is_threshold_driven_and_strict() {
        // The same row sinks or stays live by the configured window alone.
        let mut rows = vec![row_aged(1_800)];
        stamp_attention(
            &mut rows,
            now(),
            AttentionWindows {
                stalled_after_secs: 1,
                stage_stalled_after_secs: 1,
                no_request_after_secs: 60,
                tool_repeat_attention_after: 20,
                inactive_after_secs: 3_600,
                archive_after_secs: 86_400,
            },
        );
        assert!(
            !rows[0].inactive,
            "30m of silence is live under a one-hour window"
        );
        stamp_attention(
            &mut rows,
            now(),
            AttentionWindows {
                stalled_after_secs: 1,
                stage_stalled_after_secs: 1,
                no_request_after_secs: 60,
                tool_repeat_attention_after: 20,
                inactive_after_secs: 1_200,
                archive_after_secs: 86_400,
            },
        );
        assert!(
            rows[0].inactive,
            "the same row sinks under a twenty-minute window"
        );

        // The boundary is strict: the configured window is the last live second.
        let mut exact = vec![row_aged(3_600)];
        stamp_attention(
            &mut exact,
            now(),
            AttentionWindows {
                stalled_after_secs: 1,
                stage_stalled_after_secs: 1,
                no_request_after_secs: 60,
                tool_repeat_attention_after: 20,
                inactive_after_secs: 3_600,
                archive_after_secs: 86_400,
            },
        );
        assert!(!exact[0].inactive, "exactly at the window is still live");
        let mut past = vec![row_aged(3_601)];
        stamp_attention(
            &mut past,
            now(),
            AttentionWindows {
                stalled_after_secs: 1,
                stage_stalled_after_secs: 1,
                no_request_after_secs: 60,
                tool_repeat_attention_after: 20,
                inactive_after_secs: 3_600,
                archive_after_secs: 86_400,
            },
        );
        assert!(past[0].inactive, "one second past the window sinks");
    }

    #[test]
    fn process_rows_cool_and_archive_at_strict_window_boundaries() {
        let windows = AttentionWindows {
            stalled_after_secs: 1,
            stage_stalled_after_secs: 1,
            no_request_after_secs: 60,
            tool_repeat_attention_after: 20,
            inactive_after_secs: 3_600,
            archive_after_secs: 86_400,
        };
        let actual = [3_600, 3_601, 86_400, 86_401].map(|age| {
            let mut row = row_aged(age);
            row.card = RowCard::Process(ProcessCard::default());
            stamp_attention(std::slice::from_mut(&mut row), now(), windows);
            (row.inactive, row.archived, row.attention_score)
        });
        assert_eq!(
            actual,
            [
                (false, false, 0),
                (true, false, 0),
                (true, false, 0),
                (true, true, 0),
            ]
        );
    }

    #[test]
    fn archive_window_is_threshold_driven_and_strict() {
        let windows = AttentionWindows {
            stalled_after_secs: 1,
            stage_stalled_after_secs: 1,
            no_request_after_secs: 60,
            tool_repeat_attention_after: 20,
            inactive_after_secs: 3_600,
            archive_after_secs: 86_400,
        };
        let mut exact = vec![row_aged(86_400)];
        stamp_attention(&mut exact, now(), windows);
        assert!(!exact[0].archived, "exactly at archive is still warm");

        let mut past = vec![row_aged(86_401)];
        stamp_attention(&mut past, now(), windows);
        assert!(past[0].archived, "one second past archive parks");
        assert_eq!(
            past[0].attention_score,
            score::status_weight(AgentStatus::Idle),
            "archive band keeps flat status score"
        );
    }

    #[test]
    fn stamp_attention_records_score() {
        let windows = AttentionWindows {
            stalled_after_secs: 1,
            stage_stalled_after_secs: 1,
            no_request_after_secs: 60,
            tool_repeat_attention_after: 20,
            inactive_after_secs: 3_600,
            archive_after_secs: 86_400,
        };
        let mut rows = vec![row_aged(1_800)];
        rows[0].as_agent_mut().unwrap().status = AgentStatus::Waiting;
        stamp_attention(&mut rows, now(), windows);
        assert_eq!(rows[0].attention_score, 900);

        for (status, expected_score) in
            [(AgentStatus::Waiting, 1_200), (AgentStatus::Failed, 1_120)]
        {
            let mut rows = vec![row_aged(22 * 3_600)];
            rows[0].as_agent_mut().unwrap().status = status;
            stamp_attention(&mut rows, now(), windows);
            assert!(!rows[0].inactive, "an actionable row stays hot");
            assert!(!rows[0].archived);
            assert_eq!(rows[0].attention_score, expected_score);
        }
        let mut rows = vec![row_aged(22 * 3_600)];
        rows[0].as_agent_mut().unwrap().status = AgentStatus::Paused;
        stamp_attention(&mut rows, now(), windows);
        assert!(rows[0].inactive, "a provider park still cools");
    }

    #[test]
    fn attention_windows_lift_archive_below_inactive() {
        let config = AttentionConfig {
            inactive_after_secs: NonZeroU32::new(3_600).unwrap(),
            archive_after_secs: NonZeroU32::new(60).unwrap(),
            ..AttentionConfig::default()
        };

        let windows = AttentionWindows::from_config(&config);

        assert_eq!(windows.inactive_after_secs, 3_600);
        assert_eq!(
            windows.archive_after_secs, 3_601,
            "archive values at or below inactive lift to the first warm second"
        );
    }
}
