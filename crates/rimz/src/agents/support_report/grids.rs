use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use super::{AdapterReport, ElementOutcome, resolve_element_outcome};
use crate::agents::action_report::{ActionSupport, ActionVariant, UnsupportedReason};
use crate::agents::definition::AgentSpec;
use crate::agents::support_catalog::{OBSERVATION_ELEMENTS, ObservationElement};
use crate::agents::support_levels::{GridCell, GridCellState, GridRow, SupportGrids};

type Essentials = &'static [&'static [&'static str]];
type FactSpec = (&'static str, fn(&AgentSpec) -> bool);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GridRowSpec {
    pub(super) label: &'static str,
    pub(super) group: Option<&'static str>,
    pub(super) essentials: Essentials,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum AltState {
    Proven,
    Available,
    Untested,
    Unsupported,
    NoSurface,
}

impl AltState {
    const fn label(self) -> &'static str {
        match self {
            Self::Proven => "proven",
            Self::Available => "available",
            Self::Untested => "untested",
            Self::Unsupported => "unsupported",
            Self::NoSurface => "no surface",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GeneratedRegion {
    pub(super) name: &'static str,
    pub(super) body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GeneratedDoc {
    pub(super) path: PathBuf,
    pub(super) regions: Vec<GeneratedRegion>,
}

const fn feature(group: &'static str, label: &'static str, essentials: Essentials) -> GridRowSpec {
    GridRowSpec {
        label,
        group: Some(group),
        essentials,
    }
}

const fn row(label: &'static str, essentials: Essentials) -> GridRowSpec {
    GridRowSpec {
        label,
        group: None,
        essentials,
    }
}

const FACTS: &[FactSpec] = &[
    ("capabilities.authoritative_account_spend", |s| {
        s.capabilities.authoritative_account_spend
    }),
    ("capabilities.remote_control", |s| {
        s.capabilities.remote_control.pane_sessions
            || s.capabilities.remote_control.background_sessions
    }),
];

const PUBLISHED_AGENT_ORDER: &[(&str, &str)] = &[
    ("claude", "Claude Code"),
    ("codex", "Codex"),
    ("pi", "Pi"),
    ("opencode", "OpenCode"),
    ("antigravity", "Antigravity"),
    ("copilot", "Copilot"),
    ("droid", "Droid"),
    ("amp", "Amp"),
    ("kiro", "Kiro"),
    ("qwen", "Qwen"),
    ("qoder", "Qoder"),
    ("kimi", "Kimi"),
    ("grok", "Grok"),
    ("hermes", "Hermes"),
    ("omp", "OMP"),
    ("muse", "Muse"),
    ("minimax", "MiniMax Code"),
    ("deepseek", "DeepSeek"),
];

const LIVE_STATUS_ESSENTIALS: Essentials = &[&["state.turn_starts"], &["state.turn_ends"]];
const HUMAN_IN_THE_LOOP_ESSENTIALS: Essentials = &[
    &["asks.permission_waiting"],
    &["asks.question_waiting"],
    &["asks.waiting_clears"],
];
const SUBAGENTS_ESSENTIALS: Essentials = &[
    &["subagents.child_appears_at_start"],
    &["subagents.child_settles_on_stop"],
    &[
        "subagents.child_name_or_type",
        "subagents.child_task_description",
    ],
];
const PLAN_AND_QUOTA_ESSENTIALS: Essentials = &[
    &["account.subscription_plan", "account.billing_mode"],
    &[
        "account.five_hour_window",
        "account.weekly_window",
        "account.other_duration_windows",
    ],
];

pub(super) const FEATURES: &[GridRowSpec] = &[
    feature("Observability", "Live status", LIVE_STATUS_ESSENTIALS),
    feature(
        "Observability",
        "Human-in-the-loop",
        HUMAN_IN_THE_LOOP_ESSENTIALS,
    ),
    feature(
        "Observability",
        "Tool activity",
        &[
            &["state.tool_call_counted"],
            &[
                "state.editing_phase",
                "state.tool_effect_phase",
                "state.current_tool",
            ],
        ],
    ),
    feature(
        "Observability",
        "Errors and rate limits",
        &[
            &[
                "state.turn_error_label",
                "state.hookless_turn_error",
                "state.turn_limit_outcome",
            ],
            &[
                "state.usage_limit_pauses",
                "state.overload_pauses",
                "account.lapsed_subscription",
            ],
        ],
    ),
    feature("Observability", "Subagents", SUBAGENTS_ESSENTIALS),
    feature(
        "Sessions and usage",
        "Session continuity",
        &[
            &["state.resumed_session_attaches"],
            &["state.follows_fresh_clear"],
            &["state.follows_same_pane_fork", "state.rewind_updates_card"],
        ],
    ),
    feature(
        "Sessions and usage",
        "Transcripts",
        &[
            &["history.replay_finds_transcript"],
            &["history.replay_readable_messages"],
        ],
    ),
    feature(
        "Sessions and usage",
        "Context window",
        &[
            &["live_figures.context_fill"],
            &["state.compaction_finishes"],
        ],
    ),
    feature(
        "Sessions and usage",
        "Tokens and cost",
        &[
            &["live_figures.live_session_cost"],
            &["history.model_spend_dollars"],
            &["history.historical_input_output"],
        ],
    ),
    feature(
        "Sessions and usage",
        "Plan and quota",
        PLAN_AND_QUOTA_ESSENTIALS,
    ),
    feature(
        "Control",
        "Steering",
        &[
            &["deliver.send_now"],
            &["deliver.queue"],
            &["deliver.interrupt"],
        ],
    ),
    feature(
        "Control",
        "Model and reasoning effort",
        &[&["state.model_live_switches"], &["state.reasoning_effort"]],
    ),
    feature(
        "Control",
        "Launch configuration",
        &[
            &["launch_settings.model"],
            &["launch_settings.effort"],
            &["launch_settings.permission_mode"],
            &["launch_settings.resume"],
        ],
    ),
];

pub(super) const CAPABILITIES: &[GridRowSpec] = &[
    row("state", LIVE_STATUS_ESSENTIALS),
    row(
        "live",
        &[
            &["live_figures.context_fill"],
            &["state.compaction_finishes"],
            &["live_figures.live_session_cost"],
        ],
    ),
    row(
        "history",
        &[
            &["history.replay_finds_transcript"],
            &["history.replay_readable_messages"],
            &["history.model_spend_dollars"],
            &["history.historical_input_output"],
        ],
    ),
    row("account", PLAN_AND_QUOTA_ESSENTIALS),
    row("ask", HUMAN_IN_THE_LOOP_ESSENTIALS),
    row("subagents", SUBAGENTS_ESSENTIALS),
];

pub(super) const WIRING: &[GridRowSpec] = &[
    row("turn", LIVE_STATUS_ESSENTIALS),
    row("perm", &[&["asks.permission_waiting"]]),
    row("plan", &[&["asks.plan_approval_waiting"]]),
    row("ask", &[&["asks.question_waiting"]]),
    row(
        "answer",
        &[&[
            "answer.permission",
            "answer.plan_approval",
            "answer.question",
        ]],
    ),
    row(
        "compact",
        &[
            &["state.manual_compact_starts"],
            &["state.compaction_finishes"],
        ],
    ),
    row(
        "sub",
        &[
            &["subagents.child_appears_at_start"],
            &["subagents.child_settles_on_stop"],
        ],
    ),
    row("remind", &[&["launch_settings.system_text"]]),
    row(
        "bg",
        &[
            &["subagents.parent_parked_on_child"],
            &["subagents.parked_parent_settles"],
        ],
    ),
    row(
        "bgsh",
        &[
            &["subagents.background_shells_listed"],
            &["subagents.background_shell_removed"],
        ],
    ),
    row("end", &[&["state.clean_session_exit"]]),
    row(
        "usage",
        &[
            &["live_figures.context_fill"],
            &[
                "live_figures.latest_fresh_input",
                "live_figures.session_token_totals",
            ],
        ],
    ),
    row("live$", &[&["live_figures.live_session_cost"]]),
    row("install", &[&["integration_setup.hooks"]]),
    row("spend", &[&["capabilities.authoritative_account_spend"]]),
    row(
        "tools",
        &[&["state.tool_call_counted"], &["history.stats_tool_counts"]],
    ),
    row("remote", &[&["capabilities.remote_control"]]),
];

pub(super) const LIFECYCLE: &[GridRowSpec] = &[
    row("registered", &[&["state.card_before_first_prompt"]]),
    row("turn_started", &[&["state.turn_starts"]]),
    row("turn_ended", &[&["state.turn_ends"]]),
    row("tool_used", &[&["state.tool_call_counted"]]),
    row(
        "awaiting_input",
        &[&["asks.permission_waiting", "asks.question_waiting"]],
    ),
    row("subagent_started", &[&["subagents.child_appears_at_start"]]),
    row("subagent_stopped", &[&["subagents.child_settles_on_stop"]]),
    row("compacting", &[&["state.manual_compact_starts"]]),
    row("compaction_ended", &[&["state.compaction_finishes"]]),
    row("ended", &[&["state.clean_session_exit"]]),
];

const ALL_GRIDS: &[(&str, &[GridRowSpec])] = &[
    ("features", FEATURES),
    ("capabilities", CAPABILITIES),
    ("wiring", WIRING),
    ("lifecycle", LIFECYCLE),
];

pub(crate) fn referenced_observation_ids() -> BTreeSet<&'static str> {
    let obs_ids: BTreeSet<&'static str> = OBSERVATION_ELEMENTS.iter().map(|obs| obs.id).collect();
    ALL_GRIDS
        .iter()
        .flat_map(|(_, rows)| rows.iter())
        .flat_map(|row| row.essentials.iter())
        .flat_map(|essential| essential.iter().copied())
        .filter(|id| obs_ids.contains(id))
        .collect()
}

pub(super) fn evaluate_cell(essentials: &[&[&str]], lookup: &dyn Fn(&str) -> AltState) -> GridCell {
    let mut by_state: BTreeMap<AltState, Vec<String>> = BTreeMap::new();
    for essential in essentials {
        let evaluated: Vec<(&str, AltState)> =
            essential.iter().map(|&id| (id, lookup(id))).collect();
        let Some(best) = evaluated.iter().map(|&(_, state)| state).min() else {
            continue;
        };
        let ids: Vec<&str> = evaluated
            .iter()
            .filter_map(|&(id, state)| (state == best).then_some(id))
            .collect();
        by_state.entry(best).or_default().push(ids.join(" or "));
    }

    let state = match (
        by_state.contains_key(&AltState::Proven) || by_state.contains_key(&AltState::Available),
        by_state.contains_key(&AltState::Untested),
        by_state.contains_key(&AltState::Unsupported),
    ) {
        (false, false, false) => GridCellState::NotApplicable,
        (true, false, false) => GridCellState::Ok,
        (true, _, _) => GridCellState::Partial,
        (false, false, true) => GridCellState::Absent,
        (false, true, _) => GridCellState::Untested,
    };

    let detail = by_state
        .iter()
        .map(|(alt_state, items)| format!("{}: {}", alt_state.label(), items.join(", ")))
        .collect::<Vec<_>>()
        .join("; ");

    GridCell { state, detail }
}

pub(super) struct AdapterGridInputs<'a> {
    pub(super) spec: &'a AgentSpec,
    pub(super) actions: &'a [(ActionVariant, ActionSupport)],
    pub(super) newest_outcomes: Option<&'a [(&'static str, ElementOutcome)]>,
}

pub(super) fn build_grids(
    observation_elements: &[ObservationElement],
    adapters: &[AdapterGridInputs<'_>],
) -> Result<SupportGrids, String> {
    use ActionSupport::Available;
    use AltState::{NoSurface, Proven, Unsupported, Untested};
    use UnsupportedReason::{AdapterUnsupported, NoRequestPath, UnverifiedFallback};

    let mut state_maps = Vec::with_capacity(adapters.len());
    for input in adapters {
        let mut states = BTreeMap::new();
        for (idx, element) in observation_elements.iter().enumerate() {
            let state = if element.has_no_surface(input.spec.kind) {
                NoSurface
            } else {
                let resolved;
                let outcome = match input.newest_outcomes {
                    Some(outcomes) => {
                        debug_assert_eq!(element.id, outcomes[idx].0);
                        &outcomes[idx].1
                    }
                    None => {
                        resolved = resolve_element_outcome(element, input.spec, None, None)?;
                        &resolved
                    }
                };
                match outcome {
                    ElementOutcome::Observed { .. } => Proven,
                    ElementOutcome::Unsupported { .. } => Unsupported,
                    ElementOutcome::NotApplicable => NoSurface,
                    ElementOutcome::Untested => Untested,
                }
            };
            states.insert(element.id, state);
        }
        for &(variant, support) in input.actions {
            let state = match support {
                Available => AltState::Available,
                ActionSupport::Unsupported(AdapterUnsupported) => Unsupported,
                ActionSupport::Unsupported(NoRequestPath) => NoSurface,
                ActionSupport::Unsupported(UnverifiedFallback) => Untested,
            };
            states.insert(variant.id(), state);
        }
        for &(id, holds) in FACTS {
            let state = if holds(input.spec) {
                AltState::Available
            } else {
                Unsupported
            };
            states.insert(id, state);
        }
        state_maps.push(states);
    }

    let build_one = |rows: &[GridRowSpec]| -> Vec<GridRow> {
        rows.iter()
            .map(|row| GridRow {
                label: row.label.to_owned(),
                group: row.group.map(str::to_owned),
                cells: state_maps
                    .iter()
                    .map(|states| {
                        evaluate_cell(row.essentials, &|id| {
                            states.get(id).copied().unwrap_or(Untested)
                        })
                    })
                    .collect(),
            })
            .collect()
    };

    Ok(SupportGrids {
        features: build_one(FEATURES),
        capabilities: build_one(CAPABILITIES),
        wiring: build_one(WIRING),
        lifecycle: build_one(LIFECYCLE),
    })
}

pub(super) fn splice_generated_region(
    content: &str,
    name: &str,
    body: &str,
) -> Result<String, String> {
    let begin = format!("<!-- BEGIN GENERATED: support-grid {name} -->");
    let end = format!("<!-- END GENERATED: support-grid {name} -->");
    let (before, after) = content
        .split_once(&begin)
        .and_then(|(before, rest)| rest.split_once(&end).map(|(_, after)| (before, after)))
        .ok_or_else(|| format!("missing generated markers `{begin}` / `{end}`"))?;
    let nl = if body.ends_with('\n') { "" } else { "\n" };
    Ok(format!("{before}{begin}\n{body}{nl}{end}{after}"))
}

pub(super) fn render_markdown_region(
    rows: &[GridRow],
    adapters: &[AdapterReport],
    code_headers: bool,
    action_note: Option<&str>,
) -> String {
    let adapter_index: BTreeMap<&str, usize> = adapters
        .iter()
        .enumerate()
        .map(|(idx, adapter)| (adapter.summary.kind.as_str(), idx))
        .collect();

    let mut out = String::new();
    for (group_idx, group_rows) in rows.chunk_by(|a, b| a.group == b.group).enumerate() {
        if group_idx > 0 {
            out.push('\n');
        }
        if let Some(title) = group_rows[0].group.as_deref() {
            let _ = writeln!(out, "### {title}\n");
        }
        out.push_str("| Agent |");
        for row in group_rows {
            if code_headers {
                let _ = write!(out, " `{}` |", row.label);
            } else {
                let _ = write!(out, " {} |", row.label);
            }
        }
        out.push_str("\n| --- |");
        for _ in group_rows {
            out.push_str(" :--: |");
        }
        out.push('\n');
        for &(kind, published_name) in PUBLISHED_AGENT_ORDER {
            let Some(&idx) = adapter_index.get(kind) else {
                continue;
            };
            let _ = write!(out, "| {published_name} |");
            for row in group_rows {
                let _ = write!(out, " {} |", row.cells[idx].state.glyph());
            }
            out.push('\n');
        }
    }

    out.push_str("\n<sub>● all essentials proven · ◐ some proven · ✗ unsupported · ? untested · – does not apply.");
    if let Some(note) = action_note {
        let _ = write!(out, " {note}");
    }
    out.push_str("</sub>\n");
    out
}

pub(super) fn published_doc_specs(
    repo_root: &Path,
    grids: &SupportGrids,
    adapters: &[AdapterReport],
) -> Vec<GeneratedDoc> {
    let features = render_markdown_region(
        &grids.features,
        adapters,
        false,
        Some(
            "Steering and Launch configuration rest on the action report, where ● or ◐ means RimZ implements the action and not that a live agent answered.",
        ),
    );
    let wiring = render_markdown_region(
        &grids.wiring,
        adapters,
        true,
        Some(
            "`answer`, `remind`, and `install` rest on the action report (and `spend` and `remote` on typed adapter facts), where ● means RimZ implements the action or capability and not that a live agent answered.",
        ),
    );
    let lifecycle = render_markdown_region(&grids.lifecycle, adapters, true, None);
    let region = |name, body| GeneratedRegion { name, body };

    vec![
        GeneratedDoc {
            path: repo_root.join("README.md"),
            regions: vec![region("features", features.clone())],
        },
        GeneratedDoc {
            path: repo_root.join("docs/reference/agent-support.md"),
            regions: vec![
                region("features", features),
                region("wiring", wiring),
                region("lifecycle", lifecycle),
            ],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::registry::{BUILTINS, spec_by_kind};

    fn unknown_grid_ids(
        rows: &[GridRowSpec],
        valid_ids: &BTreeSet<&'static str>,
    ) -> Vec<&'static str> {
        rows.iter()
            .flat_map(|row| row.essentials.iter())
            .flat_map(|essential| essential.iter().copied())
            .filter(|id| !valid_ids.contains(id))
            .collect()
    }

    #[test]
    fn cell_rule_covers_every_mark_or_groups_and_dropped_essentials() {
        const P: AltState = AltState::Proven;
        const A: AltState = AltState::Available;
        const U: AltState = AltState::Untested;
        const X: AltState = AltState::Unsupported;
        const N: AltState = AltState::NoSurface;
        use GridCellState::{Absent, NotApplicable, Ok, Partial, Untested};

        const AB: Essentials = &[&["a"], &["b"]];
        const AB_C: Essentials = &[&["a", "b"], &["c"]];
        const AB_CD: Essentials = &[&["a", "b"], &["c", "d"]];
        const OR_AB: Essentials = &[&["a", "b"]];
        type CellCase = (Essentials, &'static [AltState], GridCellState, &'static str);

        let cases: &[CellCase] = &[
            (AB, &[P, P], Ok, "proven: a, b"),
            (AB, &[A, A], Ok, "available: a, b"),
            (AB, &[P, A], Ok, "proven: a; available: b"),
            (AB, &[P, U], Partial, "proven: a; untested: b"),
            (AB, &[A, X], Partial, "available: a; unsupported: b"),
            (AB, &[X, X], Absent, "unsupported: a, b"),
            (AB, &[U, X], Untested, "untested: a; unsupported: b"),
            (AB_CD, &[P, U, U, X], Partial, "proven: a; untested: c"),
            (AB_C, &[N, N, P], Ok, "proven: c; no surface: a or b"),
            (AB_C, &[N, N, N], NotApplicable, "no surface: a or b, c"),
            (OR_AB, &[N, X], Absent, "unsupported: b"),
        ];

        for &(essentials, states, state, detail) in cases {
            let cell = evaluate_cell(essentials, &|id| states[(id.as_bytes()[0] - b'a') as usize]);
            assert_eq!((cell.state, cell.detail.as_str()), (state, detail));
        }
    }

    #[test]
    fn grid_row_declarations_reference_valid_ids_and_all_builtins() {
        let valid_ids: BTreeSet<&'static str> = OBSERVATION_ELEMENTS
            .iter()
            .map(|obs| obs.id)
            .chain(ActionVariant::ALL.into_iter().map(ActionVariant::id))
            .chain(FACTS.iter().map(|&(id, _)| id))
            .collect();
        for &(name, rows) in ALL_GRIDS {
            assert_eq!(
                unknown_grid_ids(rows, &valid_ids),
                Vec::<&str>::new(),
                "{name}"
            );
        }
        assert_eq!(
            unknown_grid_ids(&[row("bogus", &[&["state.does_not_exist"]])], &valid_ids),
            vec!["state.does_not_exist"]
        );

        let builtins: BTreeSet<&str> = BUILTINS.iter().map(|def| def.spec().kind).collect();
        let published: BTreeSet<&str> = PUBLISHED_AGENT_ORDER.iter().map(|&(k, _)| k).collect();
        assert_eq!(PUBLISHED_AGENT_ORDER.len(), BUILTINS.len());
        assert_eq!(published, builtins);
    }

    #[test]
    fn generated_doc_region_splices_between_markers_and_rejects_missing() {
        let original = "Before.\n\n<!-- BEGIN GENERATED: support-grid features -->\nold\n<!-- END GENERATED: support-grid features -->\n\nAfter.\n";
        let spliced = splice_generated_region(original, "features", "new\n").expect("splices");
        assert_eq!(
            spliced,
            "Before.\n\n<!-- BEGIN GENERATED: support-grid features -->\nnew\n<!-- END GENERATED: support-grid features -->\n\nAfter.\n"
        );
        let err = splice_generated_region("No markers.\n", "features", "x\n")
            .expect_err("missing markers must fail");
        assert!(
            err.contains("BEGIN GENERATED: support-grid features"),
            "{err}"
        );
    }

    #[test]
    fn no_surface_wins_over_unsupported_and_unverified_fallback_is_untested() {
        let fallback = ActionSupport::Unsupported(UnsupportedReason::UnverifiedFallback);
        let actions = [
            (ActionVariant::DeliverSendNow, fallback),
            (ActionVariant::DeliverQueue, fallback),
            (ActionVariant::DeliverInterrupt, fallback),
        ];
        let grids = build_grids(
            OBSERVATION_ELEMENTS,
            &[AdapterGridInputs {
                spec: spec_by_kind("pi").expect("pi built-in exists"),
                actions: &actions,
                newest_outcomes: None,
            }],
        )
        .expect("grids build");

        let plan = grids
            .wiring
            .iter()
            .find(|r| r.label == "plan")
            .expect("plan");
        assert_eq!(plan.cells[0].state, GridCellState::NotApplicable);
        assert_eq!(
            plan.cells[0].detail,
            "no surface: asks.plan_approval_waiting"
        );

        let steering = grids
            .features
            .iter()
            .find(|r| r.label == "Steering")
            .expect("steering");
        assert_eq!(steering.cells[0].state, GridCellState::Untested);
        assert_eq!(
            steering.cells[0].detail,
            "untested: deliver.send_now, deliver.queue, deliver.interrupt"
        );
    }
}
