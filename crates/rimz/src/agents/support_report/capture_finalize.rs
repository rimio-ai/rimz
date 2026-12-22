use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::collector::{CheckpointProjected, trace_sample};
use super::trim_tests::{minimize_sample_json, verify_trim_stamp};
use crate::agents::samples::tests::check_sample_sanitization;
use crate::agents::samples::{
    Checkpoint, CheckpointAccountStatus, CheckpointHistoryEffort, CheckpointHistoryFastPricing,
    CheckpointHistorySpendDedup, CheckpointHistorySubagentSpend, CheckpointOpenAsk,
    CheckpointOpenAskEvent, CheckpointPromptCacheClock, CheckpointSubAgent,
    CheckpointSubagentTurnDedup, InputStep, Sample, Step, parse_sample,
};
use crate::agents::state::AgentStatus;
use crate::agents::support_catalog::{CheckWitness, OBSERVATION_ELEMENTS};
use crate::ids::AgentSessionId;

const CAPTURE_FINALIZE_ENV: &str = "RIMZ_CAPTURE_FINALIZE";
const BACKGROUND_SCRIPT_SHIFT_MS: u32 = 31_000;
const NO_REQUEST_ALERT_SHIFT_MS: u32 = 62_000;

#[derive(Debug, Deserialize)]
struct CaptureFinalizeSpec {
    staged_dir: PathBuf,
    out_dir: PathBuf,
    report_path: PathBuf,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum CaptureFinalizeStatus {
    Written,
    Failed,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct CaptureFinalizeEntry {
    scenario: String,
    adapter: String,
    version: String,
    status: CaptureFinalizeStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct CaptureFinalizeReport {
    entries: Vec<CaptureFinalizeEntry>,
}

#[derive(Clone, Copy, Debug)]
struct ProbeSlot {
    after_input: usize,
    offset_ms: Option<u32>,
}

#[derive(Clone, Debug, Default)]
struct SlotAssignment {
    witnesses: Vec<CheckWitness>,
    include_waiting_ask_open: bool,
    include_waiting_ask_retired: bool,
    include_account_login: bool,
    include_account_switch: bool,
    fallback: bool,
}

impl SlotAssignment {
    fn is_empty(&self) -> bool {
        self.witnesses.is_empty()
            && !self.include_waiting_ask_open
            && !self.include_waiting_ask_retired
            && !self.include_account_login
            && !self.include_account_switch
            && !self.fallback
    }
}

fn finalize_staged_dir(staged_dir: &Path, out_dir: &Path) -> Result<CaptureFinalizeReport, String> {
    let mut files: Vec<PathBuf> = fs::read_dir(staged_dir)
        .map_err(|err| format!("reading staged dir `{}`: {err}", staged_dir.display()))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();

    let mut report = CaptureFinalizeReport::default();
    for path in files {
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) => {
                report.entries.push(CaptureFinalizeEntry {
                    scenario: path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("unknown")
                        .to_owned(),
                    adapter: String::new(),
                    version: String::new(),
                    status: CaptureFinalizeStatus::Failed,
                    output_path: None,
                    error: Some(format!("reading `{}`: {err}", path.display())),
                });
                continue;
            }
        };
        let entry = finalize_one_sample(&path, &raw, out_dir);
        report.entries.push(entry);
    }
    Ok(report)
}

fn finalize_one_sample(path: &Path, raw: &str, out_dir: &Path) -> CaptureFinalizeEntry {
    let fallback_scenario = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_owned();
    let mut sample: Sample = match serde_json::from_str(raw) {
        Ok(sample) => sample,
        Err(err) => {
            return CaptureFinalizeEntry {
                scenario: fallback_scenario,
                adapter: String::new(),
                version: String::new(),
                status: CaptureFinalizeStatus::Failed,
                output_path: None,
                error: Some(format!("deserializing staged sample: {err}")),
            };
        }
    };
    let scenario = sample.scenario.clone();
    let adapter = sample.adapter.clone();
    let version = sample.version.clone();

    if let Err(err) = finalize_sample_pipeline(&mut sample, out_dir) {
        return CaptureFinalizeEntry {
            scenario,
            adapter,
            version,
            status: CaptureFinalizeStatus::Failed,
            output_path: None,
            error: Some(err),
        };
    }

    let output_path = out_dir
        .join(&adapter)
        .join(&version)
        .join(format!("{scenario}.json"));
    CaptureFinalizeEntry {
        scenario,
        adapter,
        version,
        status: CaptureFinalizeStatus::Written,
        output_path: Some(output_path),
        error: None,
    }
}

fn finalize_sample_pipeline(sample: &mut Sample, out_dir: &Path) -> Result<(), String> {
    synthesize_checkpoints(sample)?;
    let with_checkpoints_json = serde_json::to_string_pretty(sample)
        .map_err(|err| format!("serializing checkpointed sample: {err}"))?;
    let parsed_before_trim = parse_sample(&with_checkpoints_json)
        .map_err(|err| format!("validating checkpointed sample: {err}"))?;
    check_sample_sanitization(&parsed_before_trim)
        .map_err(|err| format!("sanitization check failed: {err}"))?;

    let minimized = minimize_sample_json(&with_checkpoints_json)
        .map_err(|err| format!("minimizing sample: {err}"))?;
    verify_trim_stamp(&minimized).map_err(|err| format!("verifying trim stamp: {err}"))?;
    let parsed_after_trim =
        parse_sample(&minimized).map_err(|err| format!("validating minimized sample: {err}"))?;
    check_sample_sanitization(&parsed_after_trim)
        .map_err(|err| format!("post-trim sanitization check failed: {err}"))?;

    let dest_dir = out_dir.join(&sample.adapter).join(&sample.version);
    fs::create_dir_all(&dest_dir)
        .map_err(|err| format!("creating `{}`: {err}", dest_dir.display()))?;
    let dest_path = dest_dir.join(format!("{}.json", sample.scenario));
    let tmp_path = dest_dir.join(format!(".{}.json.tmp", sample.scenario));
    fs::write(&tmp_path, &minimized)
        .map_err(|err| format!("writing `{}`: {err}", tmp_path.display()))?;
    fs::rename(&tmp_path, &dest_path).map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        format!("renaming to `{}`: {err}", dest_path.display())
    })?;
    Ok(())
}

fn scenario_witnesses(scenario: &str) -> Vec<CheckWitness> {
    let mut out = Vec::new();
    for element in OBSERVATION_ELEMENTS {
        let Some(check) = element.check else {
            continue;
        };
        if check.scenario != scenario {
            continue;
        }
        for &witness in check.witnesses {
            if !out.contains(&witness) {
                out.push(witness);
            }
        }
    }
    out
}

fn build_probe_template(witnesses: &[CheckWitness]) -> Checkpoint {
    let mut cp = Checkpoint::default();
    for &witness in witnesses {
        match witness {
            CheckWitness::PromptCacheClock => {
                cp.prompt_cache_clock = Some(CheckpointPromptCacheClock {
                    ceiling_secs: 0,
                    last_request_offset_ms: None,
                });
            }
            CheckWitness::AccountId
            | CheckWitness::AccountPlan
            | CheckWitness::AccountMetered(_)
            | CheckWitness::AccountSignedOut
            | CheckWitness::AccountFiveHourWindow
            | CheckWitness::AccountWeeklyWindow
            | CheckWitness::AccountOtherDurationWindow
            | CheckWitness::AccountModelSubLimit
            | CheckWitness::AccountExtraCredits
            | CheckWitness::AccountGatewaySpendLimit
            | CheckWitness::AccountCapacity
            | CheckWitness::AccountLapsedSubscription
            | CheckWitness::AccountCredentialSwitch => {
                cp.account_id = Some(String::new());
            }
            CheckWitness::HistoryTranscriptPath => {
                cp.history_transcript_path = Some(String::new());
            }
            CheckWitness::HistoryReadableMessages => {
                cp.history_messages = Some(Vec::new());
            }
            CheckWitness::HistoryEffortTokens => {
                cp.history_effort = Some(empty_history_effort());
            }
            CheckWitness::HistoryOutsideRimzSpend
            | CheckWitness::HistoryWorkspaceSpend
            | CheckWitness::HistoryInputOutput
            | CheckWitness::HistoryCacheReads
            | CheckWitness::HistoryModelSpendDollars
            | CheckWitness::HistoryStatsToolCounts
            | CheckWitness::HistoryModelTokensPerSec => {
                cp.history_outside_rimz = Some(false);
            }
            CheckWitness::HistoryCacheWrites => {
                cp.history_effort = Some(empty_history_effort());
                cp.history_outside_rimz = Some(false);
            }
            CheckWitness::HistoryFastModePricing => {
                cp.history_fast_pricing = Some(CheckpointHistoryFastPricing {
                    fast_entries: 0,
                    standard_entries: 0,
                    fast_usd_micros: 0,
                    fast_as_standard_usd_micros: 0,
                    standard_usd_micros: 0,
                });
            }
            CheckWitness::HistorySpendDedup => {
                cp.history_spend_dedup = Some(CheckpointHistorySpendDedup {
                    raw_entries: 0,
                    counted_entries: 0,
                    raw_tokens: 0,
                    counted_tokens: 0,
                });
            }
            CheckWitness::HistorySubagentSpend => {
                cp.history_effort = Some(empty_history_effort());
                cp.history_subagent_spend = Some(CheckpointHistorySubagentSpend {
                    stats_entries: 0,
                    stats_tokens: 0,
                    stats_usd_micros: 0,
                    effort_subagents: 0,
                    effort_tokens: 0,
                });
            }
            CheckWitness::SubagentTurnDedup => {
                cp.history_effort = Some(empty_history_effort());
                cp.subagent_turn_dedup = Some(CheckpointSubagentTurnDedup {
                    raw_tokens: 0,
                    raw_usd_micros: 0,
                    raw_child_tokens: 0,
                    raw_child_usd_micros: 0,
                    stats_tokens: 0,
                    stats_usd_micros: 0,
                    stats_child_tokens: 0,
                    stats_child_usd_micros: 0,
                    effort_tokens: 0,
                    effort_usd_micros: 0,
                    effort_subagent_tokens: 0,
                    effort_subagent_usd_micros: 0,
                });
            }
            CheckWitness::PlanBody => {
                cp.plan_body = Some(crate::agents::samples::CheckpointPlanBody::Absent);
            }
            _ => {}
        }
    }
    cp
}

fn empty_history_effort() -> CheckpointHistoryEffort {
    CheckpointHistoryEffort {
        input: 0,
        output: 0,
        cache_write: 0,
        cache_read: 0,
        display_total: 0,
        cost_usd_micros: None,
        cache_write_usd_micros: 0,
    }
}

fn build_probe_slots(
    sample: &Sample,
    inputs: &[InputStep],
    witnesses: &[CheckWitness],
) -> Vec<ProbeSlot> {
    let shift_background = sample.scenario == "background_script"
        || witnesses.contains(&CheckWitness::BackgroundScriptShown);
    let shift_no_request = sample.scenario == "no_request_alert";
    let mut slots = Vec::with_capacity(inputs.len() * 2);
    for (idx, input) in inputs.iter().enumerate() {
        slots.push(ProbeSlot {
            after_input: idx,
            offset_ms: None,
        });
        let next_offset = inputs.get(idx + 1).map(|next| next.offset_ms);
        if shift_background {
            let shifted = input.offset_ms.saturating_add(BACKGROUND_SCRIPT_SHIFT_MS);
            if next_offset.is_none_or(|next| next >= shifted) {
                slots.push(ProbeSlot {
                    after_input: idx,
                    offset_ms: Some(shifted),
                });
            }
        }
        if shift_no_request {
            let shifted = input.offset_ms.saturating_add(NO_REQUEST_ALERT_SHIFT_MS);
            if next_offset.is_none_or(|next| next >= shifted) {
                slots.push(ProbeSlot {
                    after_input: idx,
                    offset_ms: Some(shifted),
                });
            }
        }
    }
    slots
}

fn assemble_steps(inputs: &[InputStep], checkpoints: &[(ProbeSlot, Checkpoint)]) -> Vec<Step> {
    let mut steps = Vec::with_capacity(inputs.len() + checkpoints.len());
    let mut cp_idx = 0;
    for (input_idx, input) in inputs.iter().enumerate() {
        steps.push(Step::Input(input.clone()));
        while let Some((slot, cp)) = checkpoints.get(cp_idx) {
            if slot.after_input != input_idx {
                break;
            }
            steps.push(Step::Checkpoint(Box::new(cp.clone())));
            cp_idx += 1;
        }
    }
    steps
}

fn synthesize_checkpoints(sample: &mut Sample) -> Result<(), String> {
    if sample
        .steps
        .iter()
        .any(|step| matches!(step, Step::Checkpoint(_)))
    {
        return Ok(());
    }

    let inputs: Vec<InputStep> = sample
        .steps
        .iter()
        .filter_map(|step| match step {
            Step::Input(input) => Some(input.clone()),
            Step::Checkpoint(_) => None,
        })
        .collect();
    if inputs.is_empty() {
        return Err("staged sample has no input steps".to_owned());
    }

    let witnesses = scenario_witnesses(&sample.scenario);
    let probe_template = build_probe_template(&witnesses);
    let probe_slots = build_probe_slots(sample, &inputs, &witnesses);
    let probe_checkpoints: Vec<(ProbeSlot, Checkpoint)> = probe_slots
        .iter()
        .map(|&slot| {
            let mut cp = probe_template.clone();
            cp.offset_ms = slot.offset_ms;
            (slot, cp)
        })
        .collect();

    let mut probe_sample = sample.clone();
    probe_sample.steps = assemble_steps(&inputs, &probe_checkpoints);
    let probe_trace = trace_sample(&probe_sample)?;
    if probe_trace.checkpoints.len() != probe_slots.len() {
        return Err(format!(
            "probe trace returned {} checkpoints for {} slots",
            probe_trace.checkpoints.len(),
            probe_slots.len()
        ));
    }

    let projected: Vec<&CheckpointProjected> = probe_trace
        .checkpoints
        .iter()
        .map(|cp| &cp.projected)
        .collect();
    let resolved_offsets: Vec<i64> = probe_trace
        .checkpoints
        .iter()
        .map(|cp| cp.resolved_offset_ms)
        .collect();

    let mut assignments: BTreeMap<usize, SlotAssignment> = BTreeMap::new();
    let mut single_witnesses = Vec::new();

    for &witness in &witnesses {
        match witness {
            CheckWitness::WaitingAskCleared => {
                if let Some((open_idx, retired_idx)) = find_waiting_ask_cleared_pair(&projected) {
                    assignments
                        .entry(open_idx)
                        .or_default()
                        .include_waiting_ask_open = true;
                    assignments
                        .entry(retired_idx)
                        .or_default()
                        .include_waiting_ask_retired = true;
                }
            }
            CheckWitness::AccountSignedOut => {
                if let Some((in_idx, out_idx)) = find_account_signed_out_pair(&projected) {
                    assignments.entry(in_idx).or_default().include_account_login = true;
                    assignments
                        .entry(out_idx)
                        .or_default()
                        .include_account_login = true;
                }
            }
            CheckWitness::AccountCredentialSwitch => {
                if let Some((early_idx, late_idx)) =
                    find_account_credential_switch_pair(&projected, &resolved_offsets)
                {
                    assignments
                        .entry(early_idx)
                        .or_default()
                        .include_account_switch = true;
                    assignments
                        .entry(late_idx)
                        .or_default()
                        .include_account_switch = true;
                }
            }
            _ => single_witnesses.push(witness),
        }
    }

    let mut matching_slots_by_witness: Vec<(CheckWitness, Vec<usize>)> = Vec::new();
    for witness in single_witnesses {
        let mut slots = Vec::new();
        for (slot_idx, slot) in probe_slots.iter().enumerate() {
            let prior_offset = slot
                .after_input
                .checked_sub(1)
                .map(|idx| inputs[idx].offset_ms);
            let mut candidate = Checkpoint {
                offset_ms: slot.offset_ms,
                ..Checkpoint::default()
            };
            populate_witness_fields(&mut candidate, projected[slot_idx], witness);
            if candidate.has_assertion() && witness.matches(&candidate, prior_offset) {
                slots.push(slot_idx);
            }
        }
        if !slots.is_empty() {
            matching_slots_by_witness.push((witness, slots));
        }
    }

    let mut uncovered: BTreeSet<usize> = (0..matching_slots_by_witness.len()).collect();
    while !uncovered.is_empty() {
        let mut covered_now = Vec::new();
        for &w_idx in &uncovered {
            let (witness, ref slots) = matching_slots_by_witness[w_idx];
            if let Some(&existing_slot) = slots.iter().rev().find(|s| assignments.contains_key(s)) {
                assignments
                    .entry(existing_slot)
                    .or_default()
                    .witnesses
                    .push(witness);
                covered_now.push(w_idx);
            }
        }
        for w_idx in covered_now {
            uncovered.remove(&w_idx);
        }
        if uncovered.is_empty() {
            break;
        }

        let mut counts: BTreeMap<usize, usize> = BTreeMap::new();
        for &w_idx in &uncovered {
            for &slot_idx in &matching_slots_by_witness[w_idx].1 {
                *counts.entry(slot_idx).or_insert(0) += 1;
            }
        }
        let Some((&best_slot, _)) = counts
            .iter()
            .max_by_key(|&(&slot_idx, &count)| (count, slot_idx))
        else {
            break;
        };
        let mut newly_covered = Vec::new();
        for &w_idx in &uncovered {
            let (witness, ref slots) = matching_slots_by_witness[w_idx];
            if slots.contains(&best_slot) {
                assignments
                    .entry(best_slot)
                    .or_default()
                    .witnesses
                    .push(witness);
                newly_covered.push(w_idx);
            }
        }
        for w_idx in newly_covered {
            uncovered.remove(&w_idx);
        }
    }

    assignments.retain(|_, assignment| !assignment.is_empty());
    if assignments.is_empty() {
        let last_slot = probe_slots.len().saturating_sub(1);
        assignments.entry(last_slot).or_default().fallback = true;
    }

    let selected: Vec<(ProbeSlot, SlotAssignment)> = assignments
        .into_iter()
        .map(|(slot_idx, assignment)| (probe_slots[slot_idx], assignment))
        .collect();

    let first_pass_checkpoints: Vec<(ProbeSlot, Checkpoint)> = selected
        .iter()
        .zip(selected.iter().map(|(slot, _)| {
            probe_slots
                .iter()
                .position(|candidate| {
                    candidate.after_input == slot.after_input
                        && candidate.offset_ms == slot.offset_ms
                })
                .unwrap_or(0)
        }))
        .map(|((slot, assignment), orig_idx)| {
            let cp =
                build_assigned_checkpoint(projected[orig_idx], *slot, assignment, &sample.scenario);
            (*slot, cp)
        })
        .collect();

    let mut second_sample = sample.clone();
    second_sample.steps = assemble_steps(&inputs, &first_pass_checkpoints);
    let second_trace = trace_sample(&second_sample)?;
    if second_trace.checkpoints.len() != selected.len() {
        return Err(format!(
            "refresh trace returned {} checkpoints for {} selected slots",
            second_trace.checkpoints.len(),
            selected.len()
        ));
    }

    let final_checkpoints: Vec<(ProbeSlot, Checkpoint)> = selected
        .iter()
        .zip(second_trace.checkpoints.iter())
        .map(|((slot, assignment), trace_cp)| {
            let cp =
                build_assigned_checkpoint(&trace_cp.projected, *slot, assignment, &sample.scenario);
            (*slot, cp)
        })
        .collect();

    sample.steps = assemble_steps(&inputs, &final_checkpoints);
    let verified_trace = trace_sample(sample)?;
    if !verified_trace.unmet.is_empty() {
        return Err(format!(
            "synthesized checkpoints had {} unmet assertions after refresh",
            verified_trace.unmet.len()
        ));
    }
    Ok(())
}

fn find_waiting_ask_cleared_pair(projected: &[&CheckpointProjected]) -> Option<(usize, usize)> {
    let mut waiting_by_ordinal: BTreeMap<u32, usize> = BTreeMap::new();
    for (idx, proj) in projected.iter().enumerate() {
        if proj.status == Some(AgentStatus::Waiting)
            && let Some(CheckpointOpenAsk::Present { ordinal, .. }) = proj.open_ask
            && ordinal >= 1
        {
            waiting_by_ordinal.entry(ordinal).or_insert(idx);
        } else if proj
            .status
            .is_some_and(|status| status != AgentStatus::Waiting)
            && matches!(proj.open_ask, Some(CheckpointOpenAsk::Absent))
            && proj
                .open_ask_event
                .is_some_and(CheckpointOpenAskEvent::is_retired)
            && let Some(ordinal) = proj.retired_ask_ordinal
            && let Some(&open_idx) = waiting_by_ordinal.get(&ordinal)
        {
            return Some((open_idx, idx));
        }
    }
    None
}

fn find_account_signed_out_pair(projected: &[&CheckpointProjected]) -> Option<(usize, usize)> {
    let mut logged_in_idx = None;
    for (idx, proj) in projected.iter().enumerate() {
        let Some(login) = proj.account_login else {
            continue;
        };
        if login.status == CheckpointAccountStatus::LoggedIn
            && login.panel_present
            && login.panel_logged_in
        {
            if logged_in_idx.is_none() {
                logged_in_idx = Some(idx);
            }
        } else if let Some(in_idx) = logged_in_idx
            && login.status == CheckpointAccountStatus::LoggedOut
            && login.panel_present
            && !login.panel_logged_in
        {
            return Some((in_idx, idx));
        }
    }
    None
}

fn find_account_credential_switch_pair(
    projected: &[&CheckpointProjected],
    resolved_offsets: &[i64],
) -> Option<(usize, usize)> {
    for earlier_idx in 0..projected.len() {
        let Some(earlier_key) = projected[earlier_idx]
            .account_key_ordinal
            .filter(|&k| k > 0)
        else {
            continue;
        };
        let Some(earlier_windows) = projected[earlier_idx].account_windows.as_deref() else {
            continue;
        };
        if !windows_are_valid(earlier_windows) {
            continue;
        }
        for later_idx in (earlier_idx + 1)..projected.len() {
            let Some(later_key) = projected[later_idx].account_key_ordinal.filter(|&k| k > 0)
            else {
                continue;
            };
            if later_key == earlier_key {
                continue;
            }
            let Some(later_windows) = projected[later_idx].account_windows.as_deref() else {
                continue;
            };
            if !windows_are_valid(later_windows) {
                continue;
            }
            let later_offset = resolved_offsets[later_idx];
            let mut violated = false;
            let mut excluded = false;
            for window in earlier_windows {
                let carryable = window.used_percentage.is_some_and(|pct| pct <= 100)
                    && window
                        .resets_at_offset_ms
                        .is_some_and(|reset| reset > later_offset);
                if !carryable {
                    continue;
                }
                if later_windows.contains(window) {
                    violated = true;
                    break;
                }
                let slot_filled = later_windows
                    .iter()
                    .any(|lw| lw.duration_mins == window.duration_mins && lw.scope == window.scope);
                if !slot_filled {
                    excluded = true;
                }
            }
            if !violated && excluded {
                return Some((earlier_idx, later_idx));
            }
        }
    }
    None
}

fn build_assigned_checkpoint(
    projected: &CheckpointProjected,
    slot: ProbeSlot,
    assignment: &SlotAssignment,
    scenario: &str,
) -> Checkpoint {
    let mut cp = Checkpoint {
        offset_ms: slot.offset_ms,
        ..Checkpoint::default()
    };
    if assignment.include_waiting_ask_open {
        cp.status = projected.status;
        if is_valid_open_ask(projected.open_ask.as_ref()) {
            cp.open_ask = projected.open_ask.clone();
        }
    }
    if assignment.include_waiting_ask_retired {
        cp.status = projected.status;
        if is_valid_open_ask(projected.open_ask.as_ref()) {
            cp.open_ask = projected.open_ask.clone();
        }
        cp.open_ask_event = projected.open_ask_event;
        if projected.retired_ask_ordinal.is_some_and(|o| o >= 1) {
            cp.retired_ask_ordinal = projected.retired_ask_ordinal;
        }
    }
    if assignment.include_account_login {
        cp.account_login = projected.account_login;
    }
    if assignment.include_account_switch {
        if projected.account_key_ordinal.is_some_and(|k| k >= 1) {
            cp.account_key_ordinal = projected.account_key_ordinal;
        }
        if let Some(windows) = projected.account_windows.as_ref()
            && windows_are_valid(windows)
        {
            cp.account_windows = Some(windows.clone());
        }
    }
    for &witness in &assignment.witnesses {
        populate_witness_fields(&mut cp, projected, witness);
    }
    if assignment.fallback || !cp.has_assertion() {
        if let Some(status) = projected.status {
            cp.status = Some(status);
        } else if scenario == "untrusted_folder" && is_valid_folder_trust(&projected.folder_trust) {
            cp.folder_trust = Some(projected.folder_trust.clone());
        } else if scenario == "untrusted_hooks" && is_valid_hook_trust(&projected.hook_trust) {
            cp.hook_trust = Some(projected.hook_trust.clone());
        } else {
            cp.card_present = Some(projected.card_present);
        }
    }
    cp
}

fn populate_witness_fields(
    cp: &mut Checkpoint,
    projected: &CheckpointProjected,
    witness: CheckWitness,
) {
    match witness {
        CheckWitness::Status(_) | CheckWitness::StatusIn(_) => {
            cp.status = projected.status;
        }
        CheckWitness::ContextFillPct => {
            if let Some(pct) = projected
                .context_fill_pct
                .filter(|&p| (1..=100).contains(&p))
            {
                cp.context_fill_pct = Some(pct);
            }
        }
        CheckWitness::CardPresent(_) => {
            cp.card_present = Some(projected.card_present);
        }
        CheckWitness::AgentRowCount(_) => {
            cp.agent_row_count = Some(projected.agent_row_count);
        }
        CheckWitness::RowId => {
            if let Some(row_id) = projected.row_id.as_ref().filter(|id| {
                !id.trim().is_empty() && !AgentSessionId::from(id.as_str()).is_provisional()
            }) {
                cp.row_id = Some(row_id.clone());
            }
        }
        CheckWitness::PaneId => {
            cp.pane_id = non_empty_string(projected.pane_id.as_ref());
        }
        CheckWitness::FirstPrompt => {
            cp.first_prompt = non_empty_string(projected.first_prompt.as_ref());
        }
        CheckWitness::Prompt => {
            cp.prompt = non_empty_string(projected.prompt.as_ref());
        }
        CheckWitness::ActivityDescription => {
            cp.activity_description = non_empty_string(projected.activity_description.as_ref());
        }
        CheckWitness::TurnErrorLabel => {
            cp.turn_error_label = non_empty_string(projected.turn_error_label.as_ref());
        }
        CheckWitness::Phase(_) => {
            cp.phase = projected.phase;
        }
        CheckWitness::ToolCalls => {
            if let Some(calls) = projected.tool_calls.as_ref()
                && !calls.is_empty()
                && calls.iter().all(|(k, &v)| !k.trim().is_empty() && v > 0)
            {
                cp.tool_calls = Some(calls.clone());
            }
        }
        CheckWitness::ToolRepeat => {
            if let Some(repeat) = projected.tool_repeat.as_ref()
                && !repeat.tool.trim().is_empty()
                && repeat.count > 0
            {
                cp.tool_repeat = Some(repeat.clone());
            }
        }
        CheckWitness::CurrentTool => {
            if let Some(tool @ crate::agents::samples::CheckpointTool::Present { .. }) =
                projected.current_tool.as_ref()
            {
                cp.current_tool = Some(tool.clone());
            }
        }
        CheckWitness::PermissionTool => {
            if let Some(tool @ crate::agents::samples::CheckpointTool::Present { .. }) =
                projected.permission_tool.as_ref()
            {
                cp.permission_tool = Some(tool.clone());
            }
        }
        CheckWitness::PlanBody => {
            if let Some(body @ crate::agents::samples::CheckpointPlanBody::Present { .. }) =
                projected.plan_body.as_ref()
            {
                cp.plan_body = Some(body.clone());
            }
        }
        CheckWitness::Compacting(_) => {
            cp.compacting = projected.compacting;
        }
        CheckWitness::CompactionCount => {
            cp.compaction_count = projected.compaction_count;
        }
        CheckWitness::Model => {
            cp.model = non_empty_string(projected.model.as_ref());
        }
        CheckWitness::Effort => {
            cp.effort = non_empty_string(projected.effort.as_ref());
        }
        CheckWitness::ThinkingEnabled(_) => {
            cp.thinking_enabled = projected.thinking_enabled;
        }
        CheckWitness::Fast(_) => {
            cp.fast = projected.fast;
        }
        CheckWitness::PermissionMode => {
            cp.permission_mode = projected.permission_mode;
        }
        CheckWitness::SessionEndReason => {
            cp.session_end_reason = projected.session_end_reason;
        }
        CheckWitness::RequestRetry => {
            cp.request_retry = projected.request_retry;
        }
        CheckWitness::LastActivityOffsetMs => {
            cp.last_activity_offset_ms = projected.last_activity_offset_ms;
        }
        CheckWitness::RegisteredAtOffsetMs => {
            cp.registered_at_offset_ms = projected.registered_at_offset_ms;
        }
        CheckWitness::ReportedContextWindow => {
            cp.reported_context_window = projected.reported_context_window;
        }
        CheckWitness::CompactionScale => {
            if let Some(scale) = projected.compaction_scale
                && scale.percent <= 100
                && scale.window_percent <= 100
                && scale.precise_percent_bps.is_none_or(|b| b <= 10_000)
                && scale.window_precise_percent_bps.is_none_or(|b| b <= 10_000)
            {
                cp.compaction_scale = Some(scale);
            }
        }
        CheckWitness::PostCompactionEstimate => {
            if let Some(est) = projected.post_compaction_estimate
                && est.estimated_percent_bps <= 10_000
            {
                cp.post_compaction_estimate = Some(est);
            }
        }
        CheckWitness::LatestFreshInputTokens => {
            cp.latest_fresh_input_tokens = projected.latest_fresh_input_tokens;
        }
        CheckWitness::LatestOutputTokens => {
            cp.latest_output_tokens = projected.latest_output_tokens;
        }
        CheckWitness::LatestCacheReadTokens => {
            cp.latest_cache_read_tokens = projected.latest_cache_read_tokens;
        }
        CheckWitness::LatestCacheWriteTokens => {
            cp.latest_cache_write_tokens = projected.latest_cache_write_tokens;
        }
        CheckWitness::SessionUsage => {
            cp.session_usage = projected.session_usage;
        }
        CheckWitness::SessionCacheHitPct => {
            if let Some(pct) = projected.session_cache_hit_pct.filter(|&p| p <= 100) {
                cp.session_cache_hit_pct = Some(pct);
            }
        }
        CheckWitness::SessionElapsed => {
            cp.session_elapsed = projected.session_elapsed;
        }
        CheckWitness::SessionLinesChanged => {
            cp.session_lines_changed = projected.session_lines_changed;
        }
        CheckWitness::RunningSessionCost => {
            cp.status = projected.status;
            cp.cost_usd_micros = projected.cost_usd_micros;
        }
        CheckWitness::DefaultWindowFill => {
            cp.default_context_window = projected.default_context_window;
            if let Some(pct) = projected
                .context_fill_pct
                .filter(|&p| (1..=100).contains(&p))
            {
                cp.context_fill_pct = Some(pct);
            }
        }
        CheckWitness::PromptCacheClock => {
            cp.prompt_cache_clock = projected.prompt_cache_clock;
        }
        CheckWitness::AccountId => {
            cp.account_id = non_empty_string(projected.account_id.as_ref());
        }
        CheckWitness::AccountPlan => {
            if let Some(plan) = projected.account_plan.as_ref()
                && !plan.tier.trim().is_empty()
                && !plan.label.trim().is_empty()
                && plan.name.as_deref().is_none_or(|n| !n.trim().is_empty())
            {
                cp.account_plan = Some(plan.clone());
            }
        }
        CheckWitness::AccountMetered(_) => {
            cp.account_metered = projected.account_metered;
        }
        CheckWitness::AccountSignedOut => {
            cp.account_login = projected.account_login;
        }
        CheckWitness::AccountFiveHourWindow
        | CheckWitness::AccountWeeklyWindow
        | CheckWitness::AccountOtherDurationWindow
        | CheckWitness::AccountModelSubLimit
        | CheckWitness::AccountGatewaySpendLimit => {
            if let Some(windows) = projected.account_windows.as_ref()
                && windows_are_valid(windows)
            {
                cp.account_windows = Some(windows.clone());
            }
        }
        CheckWitness::AccountExtraCredits => {
            cp.account_extra_credits = projected.account_extra_credits;
        }
        CheckWitness::AccountCapacity => {
            if let Some(cap) = projected.account_capacity.as_ref()
                && !cap.key.trim().is_empty()
                && !cap.unit.trim().is_empty()
            {
                cp.account_capacity = Some(cap.clone());
            }
        }
        CheckWitness::AccountLapsedSubscription => {
            cp.account_entitlement = projected.account_entitlement;
            cp.account_login = projected.account_login;
        }
        CheckWitness::AccountCredentialSwitch => {
            if projected.account_key_ordinal.is_some_and(|k| k >= 1) {
                cp.account_key_ordinal = projected.account_key_ordinal;
            }
            if let Some(windows) = projected.account_windows.as_ref()
                && windows_are_valid(windows)
            {
                cp.account_windows = Some(windows.clone());
            }
        }
        CheckWitness::HistoryEffortTokens => {
            cp.history_effort = projected.history_effort;
        }
        CheckWitness::HistoryTranscriptPath => {
            cp.history_transcript_path =
                non_empty_string(projected.history_transcript_path.as_ref());
        }
        CheckWitness::HistoryReadableMessages => {
            cp.history_messages = projected.history_messages.clone();
        }
        CheckWitness::HistoryOutsideRimzSpend => {
            cp.history_outside_rimz = projected.history_outside_rimz;
            copy_history_stats(&mut cp.history_stats, projected.history_stats.as_ref());
        }
        CheckWitness::HistoryWorkspaceSpend => {
            copy_history_stats(&mut cp.history_stats, projected.history_stats.as_ref());
            copy_history_stats(
                &mut cp.history_workspace_stats,
                projected.history_workspace_stats.as_ref(),
            );
        }
        CheckWitness::HistoryInputOutput | CheckWitness::HistoryCacheReads => {
            copy_history_stats(&mut cp.history_stats, projected.history_stats.as_ref());
        }
        CheckWitness::HistoryCacheWrites => {
            copy_history_stats(&mut cp.history_stats, projected.history_stats.as_ref());
            cp.history_effort = projected.history_effort;
        }
        CheckWitness::HistoryModelSpendDollars => {
            copy_history_models(&mut cp.history_models, projected.history_models.as_ref());
        }
        CheckWitness::HistoryFastModePricing => {
            cp.history_fast_pricing = projected.history_fast_pricing;
        }
        CheckWitness::HistorySpendDedup => {
            cp.history_spend_dedup = projected.history_spend_dedup;
        }
        CheckWitness::HistorySubagentSpend => {
            cp.history_subagent_spend = projected.history_subagent_spend;
        }
        CheckWitness::HistoryStatsToolCounts => {
            copy_history_stats(&mut cp.history_stats, projected.history_stats.as_ref());
            copy_history_models(&mut cp.history_models, projected.history_models.as_ref());
            copy_history_providers(
                &mut cp.history_providers,
                projected.history_providers.as_ref(),
            );
        }
        CheckWitness::HistoryModelTokensPerSec => {
            copy_history_models(&mut cp.history_models, projected.history_models.as_ref());
            copy_history_providers(
                &mut cp.history_providers,
                projected.history_providers.as_ref(),
            );
        }
        CheckWitness::WaitingAskCleared => {
            cp.status = projected.status;
            if is_valid_open_ask(projected.open_ask.as_ref()) {
                cp.open_ask = projected.open_ask.clone();
            }
            cp.open_ask_event = projected.open_ask_event;
            if projected.retired_ask_ordinal.is_some_and(|o| o >= 1) {
                cp.retired_ask_ordinal = projected.retired_ask_ordinal;
            }
        }
        CheckWitness::WaitingWithListedBlockingAsk(_) => {
            cp.status = projected.status;
            copy_listed_asks(&mut cp.listed_asks, projected.listed_asks.as_ref());
        }
        CheckWitness::QuestionExtraCount => {
            if is_valid_open_ask(projected.open_ask.as_ref()) {
                cp.open_ask = projected.open_ask.clone();
            }
            cp.extra_questions = projected.extra_questions;
        }
        CheckWitness::RunningWithQueuedAsks => {
            cp.status = projected.status;
            if let Some(queued) = projected.queued_asks.as_ref()
                && queued
                    .iter()
                    .all(|q| q.ordinal >= 1 && !q.detail.trim().is_empty())
            {
                cp.queued_asks = Some(queued.clone());
            }
            copy_listed_asks(&mut cp.listed_asks, projected.listed_asks.as_ref());
        }
        CheckWitness::SuccessWithoutOpenAsk => {
            cp.status = projected.status;
            if is_valid_open_ask(projected.open_ask.as_ref()) {
                cp.open_ask = projected.open_ask.clone();
            }
        }
        CheckWitness::WaitingAskKeptAfterUnrelatedTool
        | CheckWitness::AskRetiredByErrorWithStatusIn(_)
        | CheckWitness::AskRetiredByResume
        | CheckWitness::WaitingAskKeptAfterParkedTurnEnd => {
            cp.status = projected.status;
            if is_valid_open_ask(projected.open_ask.as_ref()) {
                cp.open_ask = projected.open_ask.clone();
            }
            cp.open_ask_event = projected.open_ask_event;
        }
        CheckWitness::WaitingDetailFreeQuestion => {
            cp.status = projected.status;
            if is_valid_open_ask(projected.open_ask.as_ref()) {
                cp.open_ask = projected.open_ask.clone();
            }
            cp.ask_detail_present = projected.ask_detail_present;
        }
        CheckWitness::ListedQuestionWithContext
        | CheckWitness::ListedQuestionWithDescribedOption
        | CheckWitness::ListedQuestionMultiSelect
        | CheckWitness::ChildQuestionListed => {
            copy_listed_asks(&mut cp.listed_asks, projected.listed_asks.as_ref());
        }
        CheckWitness::RecordedAskAnswer => {
            if let Some(recorded) = projected.recorded_answers.as_ref()
                && recorded.iter().all(|entry| {
                    entry.ask_ordinal >= 1
                        && !entry.answers.is_empty()
                        && entry.answers.iter().all(|ans| {
                            ans.question.as_deref().is_none_or(|q| !q.trim().is_empty())
                                && ans.chosen.iter().all(|c| !c.trim().is_empty())
                                && ans.note.as_deref().is_none_or(|n| !n.trim().is_empty())
                        })
                })
            {
                cp.recorded_answers = Some(recorded.clone());
            }
        }
        CheckWitness::AutoReviewPermissionSettled => {
            cp.status = projected.status;
            cp.permission_settled = projected.permission_settled;
        }
        CheckWitness::UntrustedFolderGuidance => {
            if is_valid_folder_trust(&projected.folder_trust) {
                cp.folder_trust = Some(projected.folder_trust.clone());
            }
        }
        CheckWitness::HooksUntrustedWithRemedy => {
            if is_valid_hook_trust(&projected.hook_trust) {
                cp.hook_trust = Some(projected.hook_trust.clone());
            }
        }
        CheckWitness::NativeChildSettled
        | CheckWitness::NativeChildNamed
        | CheckWitness::NativeChildModel
        | CheckWitness::NativeChildEffort
        | CheckWitness::NativeChildTokens
        | CheckWitness::NativeChildWorking
        | CheckWitness::NativeChildCompacting
        | CheckWitness::NativeChildParked
        | CheckWitness::NativeChildStatus(_)
        | CheckWitness::NativeChildOutcome(_)
        | CheckWitness::NativeChildCompactionCount
        | CheckWitness::NativeChildDescription
        | CheckWitness::NativeChildCost => {
            copy_sub_agents(&mut cp.sub_agents, projected.sub_agents.as_ref());
        }
        CheckWitness::NativeChildToolActivity => {
            if let Some(calls) = projected.tool_calls.as_ref()
                && calls.iter().all(|(k, &v)| !k.trim().is_empty() && v > 0)
            {
                cp.tool_calls = Some(calls.clone());
            }
            if let Some(calls) = projected.child_tool_calls.as_ref()
                && calls.iter().all(|(k, &v)| !k.trim().is_empty() && v > 0)
            {
                cp.child_tool_calls = Some(calls.clone());
            }
            copy_sub_agents(&mut cp.sub_agents, projected.sub_agents.as_ref());
        }
        CheckWitness::NativeChildCompactingIsolated => {
            cp.compacting = projected.compacting;
            copy_sub_agents(&mut cp.sub_agents, projected.sub_agents.as_ref());
        }
        CheckWitness::ParentParkedRunning => {
            cp.status = projected.status;
            cp.phase = projected.phase;
        }
        CheckWitness::ParentLeftParked => {
            cp.phase = projected.phase;
            cp.parent_left_parked = projected.parent_left_parked;
        }
        CheckWitness::BackgroundShellListed => {
            copy_background_shells(
                &mut cp.background_shells,
                projected.background_shells.as_ref(),
            );
        }
        CheckWitness::BackgroundShellRemoved => {
            copy_background_shells(
                &mut cp.background_shells,
                projected.background_shells.as_ref(),
            );
            cp.background_shell_removed_by_report = projected.background_shell_removed_by_report;
        }
        CheckWitness::BackgroundScriptShown => {
            copy_shown_scripts(&mut cp.shown_scripts, projected.shown_scripts.as_ref());
        }
        CheckWitness::BackgroundScriptYieldsToOpenAsk => {
            cp.status = projected.status;
            if is_valid_open_ask(projected.open_ask.as_ref()) {
                cp.open_ask = projected.open_ask.clone();
            }
            copy_shown_scripts(&mut cp.shown_scripts, projected.shown_scripts.as_ref());
            cp.yielding_scripts = projected.yielding_scripts;
        }
        CheckWitness::ChildWaitingDelegated => {
            if let Some(wait) = projected.delegated_wait.as_ref()
                && is_valid_delegated_wait(wait)
            {
                cp.delegated_wait = Some(wait.clone());
            }
            copy_sub_agents(&mut cp.sub_agents, projected.sub_agents.as_ref());
            copy_listed_asks(&mut cp.listed_asks, projected.listed_asks.as_ref());
        }
        CheckWitness::ParentWaitClearedByChild => {
            cp.status = projected.status;
            if is_valid_open_ask(projected.open_ask.as_ref()) {
                cp.open_ask = projected.open_ask.clone();
            }
            cp.open_ask_event = projected.open_ask_event;
            copy_sub_agents(&mut cp.sub_agents, projected.sub_agents.as_ref());
        }
        CheckWitness::InterruptedNativeChildStopped => {
            if let Some(ids) = projected.interrupted_native_children.as_ref()
                && ids.iter().all(|id| !id.trim().is_empty())
            {
                cp.interrupted_native_children = Some(ids.clone());
            }
            copy_sub_agents(&mut cp.sub_agents, projected.sub_agents.as_ref());
        }
        CheckWitness::SubagentTurnDedup => {
            cp.subagent_turn_dedup = projected.subagent_turn_dedup;
        }
        CheckWitness::SubagentHeadingCountAndCost => {
            cp.subagent_heading = projected.subagent_heading;
        }
        CheckWitness::IdleAfterTurnInterrupted => {
            cp.status = projected.status;
            cp.turn_interrupted = projected.turn_interrupted;
        }
    }
}

fn non_empty_string(value: Option<&String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty()).cloned()
}

fn is_valid_open_ask(open_ask: Option<&CheckpointOpenAsk>) -> bool {
    match open_ask {
        Some(CheckpointOpenAsk::Present { ordinal, .. }) => *ordinal >= 1,
        Some(CheckpointOpenAsk::Absent) => true,
        None => false,
    }
}

fn windows_are_valid(windows: &[crate::agents::samples::CheckpointAccountWindow]) -> bool {
    let mut selectors = BTreeSet::new();
    for window in windows {
        if window.used_percentage.is_some_and(|pct| pct > 100) {
            return false;
        }
        if window
            .scope
            .as_ref()
            .is_some_and(|scope| scope.id.trim().is_empty() || scope.label.trim().is_empty())
        {
            return false;
        }
        if !selectors.insert((
            window.duration_mins,
            window.scope.as_ref().map(|s| s.id.as_str()),
        )) {
            return false;
        }
    }
    true
}

fn copy_history_stats(
    dest: &mut Option<crate::agents::samples::CheckpointHistorySpend>,
    src: Option<&crate::agents::samples::CheckpointHistorySpend>,
) {
    if let Some(spend) = src
        && spend.cache_hit_pct.is_none_or(|p| p <= 100)
        && spend.tools.keys().all(|t| !t.trim().is_empty())
    {
        *dest = Some(spend.clone());
    }
}

fn copy_history_models(
    dest: &mut Option<BTreeMap<String, crate::agents::samples::CheckpointHistoryModel>>,
    src: Option<&BTreeMap<String, crate::agents::samples::CheckpointHistoryModel>>,
) {
    if let Some(models) = src
        && models
            .values()
            .all(|row| row.tools.keys().all(|t| !t.trim().is_empty()))
    {
        *dest = Some(models.clone());
    }
}

fn copy_history_providers(
    dest: &mut Option<BTreeMap<String, crate::agents::samples::CheckpointHistoryProvider>>,
    src: Option<&BTreeMap<String, crate::agents::samples::CheckpointHistoryProvider>>,
) {
    if let Some(providers) = src
        && providers
            .iter()
            .all(|(k, row)| !k.trim().is_empty() && row.tools.keys().all(|t| !t.trim().is_empty()))
    {
        *dest = Some(providers.clone());
    }
}

fn copy_listed_asks(
    dest: &mut Option<Vec<crate::agents::samples::CheckpointListedAsk>>,
    src: Option<&Vec<crate::agents::samples::CheckpointListedAsk>>,
) {
    if let Some(asks) = src {
        let valid = asks.iter().all(|ask| {
            let owner_ok = match &ask.owner {
                crate::agents::samples::CheckpointAskOwner::Parent => true,
                crate::agents::samples::CheckpointAskOwner::Child { child_id } => {
                    !child_id.trim().is_empty()
                }
            };
            let questions_ok = ask.questions.as_ref().is_none_or(|qs| {
                qs.iter().all(|q| {
                    !q.question.trim().is_empty()
                        && q.options.iter().all(|o| {
                            !o.label.trim().is_empty()
                                && o.description
                                    .as_deref()
                                    .is_none_or(|d| !d.trim().is_empty())
                        })
                })
            });
            owner_ok
                && ask.ordinal >= 1
                && ask.detail.as_deref().is_none_or(|d| !d.trim().is_empty())
                && ask.context.as_deref().is_none_or(|c| !c.trim().is_empty())
                && questions_ok
        });
        if valid {
            *dest = Some(asks.clone());
        }
    }
}

fn copy_sub_agents(
    dest: &mut Option<Vec<CheckpointSubAgent>>,
    src: Option<&Vec<CheckpointSubAgent>>,
) {
    if let Some(children) = src {
        let mut sanitized = Vec::with_capacity(children.len());
        for child in children {
            if child.id.trim().is_empty() || child.name.trim().is_empty() {
                return;
            }
            let mut item = child.clone();
            if item
                .description
                .as_deref()
                .is_some_and(|d| d.trim().is_empty())
            {
                item.description = None;
            }
            if item.model.as_deref().is_some_and(|m| m.trim().is_empty()) {
                item.model = None;
            }
            if item.effort.as_deref().is_some_and(|e| e.trim().is_empty()) {
                item.effort = None;
            }
            if item.tokens.is_some_and(|t| t.count() == 0) {
                item.tokens = None;
            }
            sanitized.push(item);
        }
        *dest = Some(sanitized);
    }
}

fn copy_background_shells(
    dest: &mut Option<Vec<crate::agents::samples::CheckpointBackgroundShell>>,
    src: Option<&Vec<crate::agents::samples::CheckpointBackgroundShell>>,
) {
    if let Some(shells) = src
        && shells
            .iter()
            .all(|s| s.label.as_deref().is_none_or(|l| !l.trim().is_empty()))
    {
        *dest = Some(shells.clone());
    }
}

fn copy_shown_scripts(
    dest: &mut Option<Vec<crate::agents::samples::CheckpointShownScript>>,
    src: Option<&Vec<crate::agents::samples::CheckpointShownScript>>,
) {
    if let Some(scripts) = src
        && scripts.iter().all(|s| !s.label.trim().is_empty())
    {
        *dest = Some(scripts.clone());
    }
}

fn is_valid_folder_trust(trust: &crate::agents::samples::CheckpointFolderTrust) -> bool {
    match trust {
        crate::agents::samples::CheckpointFolderTrust::Restricted { answer_location }
        | crate::agents::samples::CheckpointFolderTrust::Undecided { answer_location } => {
            !answer_location.trim().is_empty()
        }
        _ => true,
    }
}

fn is_valid_hook_trust(trust: &crate::agents::samples::CheckpointHookTrust) -> bool {
    match trust {
        crate::agents::samples::CheckpointHookTrust::HooksUntrusted { hooks, fix, choice } => {
            !hooks.trim().is_empty()
                && !fix.trim().is_empty()
                && choice.as_deref().is_none_or(|c| !c.trim().is_empty())
        }
        _ => true,
    }
}

fn is_valid_delegated_wait(wait: &crate::agents::samples::CheckpointDelegatedWait) -> bool {
    match wait {
        crate::agents::samples::CheckpointDelegatedWait::Absent => true,
        crate::agents::samples::CheckpointDelegatedWait::Present {
            child_id,
            handle,
            detail,
        } => {
            !child_id.trim().is_empty()
                && !handle.trim().is_empty()
                && detail.as_deref().is_none_or(|d| !d.trim().is_empty())
        }
    }
}

#[test]
#[ignore]
fn run_capture_finalize_from_env() {
    let raw = std::env::var(CAPTURE_FINALIZE_ENV)
        .unwrap_or_else(|_| panic!("{CAPTURE_FINALIZE_ENV} must be set"));
    let spec: CaptureFinalizeSpec = serde_json::from_str(&raw)
        .unwrap_or_else(|err| panic!("invalid {CAPTURE_FINALIZE_ENV} JSON: {err}"));
    let report = finalize_staged_dir(&spec.staged_dir, &spec.out_dir)
        .unwrap_or_else(|err| panic!("capture finalize failed: {err}"));
    if let Some(parent) = spec.report_path.parent() {
        fs::create_dir_all(parent).expect("create capture finalize report parent");
    }
    let encoded = serde_json::to_string_pretty(&report).expect("encode capture finalize report");
    fs::write(&spec.report_path, encoded).expect("write capture finalize report");
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::agents::samples::{corpus_from, parse_sample};
    use crate::agents::support_report::trim_tests::verify_trim_stamp;

    fn sample_turn_ends_without_checkpoints() -> serde_json::Value {
        json!({
            "adapter": "grok",
            "version": "2.0.21",
            "scenario": "turn_ends",
            "provenance": "captured",
            "citation": "docs/externals/agent-adapter/grok-reference.md (#event-catalog); Grok Build 2.0.21 live capture dated 2026-12-13.",
            "clock_epoch": "2026-12-13T00:00:00Z",
            "workspace": "/workspace/sample",
            "steps": [
                {
                    "kind": "input",
                    "offset_ms": 100,
                    "channel": {
                        "type": "hook",
                        "event": "SessionStart",
                        "payload": {
                            "cwd": "/workspace/sample",
                            "hookEventName": "session_start",
                            "permissionMode": "default",
                            "sessionId": "00000000-0000-4000-8000-000000000001",
                            "source": "new",
                            "timestamp": "2026-12-13T00:00:00.100Z",
                            "workspaceRoot": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 200,
                    "channel": {
                        "type": "statusline",
                        "payload": {
                            "context_window": { "context_window_size": 256000 },
                            "effort": { "level": "low" },
                            "model": { "display_name": "Grok 4.6", "id": "grok-4.6" },
                            "session_id": "00000000-0000-4000-8000-000000000001",
                            "trigger": "state",
                            "version": "2.0.21",
                            "unused_noise_key": "this should be minimized away"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 300,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "cwd": "/workspace/sample",
                            "hookEventName": "user_prompt_submit",
                            "permissionMode": "default",
                            "prompt": "<PROMPT_TURN_ENDS_1>",
                            "promptId": "00000000-0000-4000-9000-000000000001",
                            "sessionId": "00000000-0000-4000-8000-000000000001",
                            "timestamp": "2026-12-13T00:00:00.300Z",
                            "workspaceRoot": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 900,
                    "channel": {
                        "type": "hook",
                        "event": "Stop",
                        "payload": {
                            "backgroundTasks": [],
                            "cwd": "/workspace/sample",
                            "hookEventName": "stop",
                            "permissionMode": "default",
                            "promptId": "00000000-0000-4000-9000-000000000001",
                            "reason": "end_turn",
                            "sessionCrons": [],
                            "sessionId": "00000000-0000-4000-8000-000000000001",
                            "timestamp": "2026-12-13T00:00:00.900Z",
                            "workspaceRoot": "/workspace/sample"
                        }
                    }
                }
            ]
        })
    }

    #[test]
    fn finalize_synthesizes_checkpoints_minimizes_and_writes_corpus_layout() {
        let dir = TempDir::new().unwrap();
        let staged = dir.path().join("staged");
        let out = dir.path().join("out");
        fs::create_dir_all(&staged).unwrap();
        fs::write(
            staged.join("turn_ends.json"),
            serde_json::to_string_pretty(&sample_turn_ends_without_checkpoints()).unwrap(),
        )
        .unwrap();

        let report = finalize_staged_dir(&staged, &out).unwrap();
        assert_eq!(report.entries.len(), 1);
        let entry = &report.entries[0];
        assert_eq!(entry.status, CaptureFinalizeStatus::Written);
        assert_eq!(entry.adapter, "grok");
        assert_eq!(entry.version, "2.0.21");
        assert_eq!(entry.scenario, "turn_ends");

        let written_path = out.join("grok/2.0.21/turn_ends.json");
        assert_eq!(entry.output_path.as_deref(), Some(written_path.as_path()));
        let written_raw = fs::read_to_string(&written_path).unwrap();
        assert!(
            !written_raw.contains("unused_noise_key"),
            "minimizer must prune unused fields:\n{written_raw}"
        );
        verify_trim_stamp(&written_raw).unwrap();
        let parsed = parse_sample(&written_raw).unwrap();
        assert!(
            parsed
                .steps
                .iter()
                .any(|step| matches!(step, crate::agents::samples::Step::Checkpoint(_))),
            "synthesized checkpoints must be present"
        );
        let loaded = corpus_from(&out).unwrap();
        assert_eq!(loaded.len(), 1);
    }

    #[test]
    fn a_captured_plan_approval_synthesizes_its_plan_body_checkpoint() {
        let path = crate::agents::samples::corpus_dir().join("claude/2.1.345/plan_approval.json");
        let mut sample = crate::agents::samples::load_sample(&path).unwrap();
        let plan_bodies = |sample: &Sample| {
            sample
                .steps
                .iter()
                .filter_map(|step| match step {
                    Step::Checkpoint(checkpoint) => checkpoint.plan_body.clone(),
                    Step::Input(_) => None,
                })
                .filter(|body| {
                    matches!(
                        body,
                        crate::agents::samples::CheckpointPlanBody::Present { .. }
                    )
                })
                .collect::<Vec<_>>()
        };
        let recorded = plan_bodies(&sample);
        assert!(!recorded.is_empty(), "the corpus sample records a plan");
        sample
            .steps
            .retain(|step| !matches!(step, Step::Checkpoint(_)));
        synthesize_checkpoints(&mut sample).unwrap();
        let synthesized = plan_bodies(&sample);
        assert!(!synthesized.is_empty(), "a capture pins the plan it saw");
        assert!(
            synthesized.iter().all(|body| recorded.contains(body)),
            "{synthesized:?}"
        );
    }

    #[test]
    fn a_trust_fallback_pins_only_a_trust_projection_worth_reading() {
        use crate::agents::samples::{CheckpointFolderTrust, CheckpointHookTrust};
        let mut raw = sample_turn_ends_without_checkpoints();
        raw["steps"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({ "kind": "checkpoint", "card_present": false }));
        let trace = trace_sample(&parse_sample(&raw.to_string()).unwrap()).unwrap();
        let base = trace.checkpoints[0].projected.clone();
        assert_eq!(base.status, None);
        let slot = ProbeSlot {
            after_input: 0,
            offset_ms: None,
        };
        let assignment = SlotAssignment {
            fallback: true,
            ..SlotAssignment::default()
        };
        let folder = |answer_location: &str| CheckpointFolderTrust::Undecided {
            answer_location: answer_location.to_owned(),
        };
        let hooks = |fix: &str| CheckpointHookTrust::HooksUntrusted {
            hooks: "Stop".to_owned(),
            fix: fix.to_owned(),
            choice: None,
        };
        let pinned = |folder_trust, hook_trust, scenario| {
            let projected = CheckpointProjected {
                folder_trust,
                hook_trust,
                ..base.clone()
            };
            let checkpoint = build_assigned_checkpoint(&projected, slot, &assignment, scenario);
            (
                checkpoint.folder_trust,
                checkpoint.hook_trust,
                checkpoint.card_present,
            )
        };
        assert_eq!(
            [
                pinned(folder("the pane"), hooks("run /hooks"), "untrusted_folder"),
                pinned(folder(" "), hooks("run /hooks"), "untrusted_folder"),
                pinned(folder("the pane"), hooks("run /hooks"), "untrusted_hooks"),
                pinned(folder("the pane"), hooks(" "), "untrusted_hooks"),
            ],
            [
                (Some(folder("the pane")), None, None),
                (None, None, Some(false)),
                (None, Some(hooks("run /hooks")), None),
                (None, None, Some(false)),
            ]
        );
    }

    #[test]
    fn finalize_rejects_unsanitized_staged_sample() {
        let dir = TempDir::new().unwrap();
        let staged = dir.path().join("staged");
        let out = dir.path().join("out");
        fs::create_dir_all(&staged).unwrap();
        let mut dirty = sample_turn_ends_without_checkpoints();
        dirty["steps"][2]["channel"]["payload"]["prompt"] = json!("leaked /home/alice/secret");
        fs::write(
            staged.join("turn_ends.json"),
            serde_json::to_string_pretty(&dirty).unwrap(),
        )
        .unwrap();

        let report = finalize_staged_dir(&staged, &out).unwrap();
        assert_eq!(report.entries.len(), 1);
        assert_eq!(report.entries[0].status, CaptureFinalizeStatus::Failed);
        assert!(
            report.entries[0]
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("/home/"),
            "expected sanitization error, got {:?}",
            report.entries[0].error
        );
        assert!(!out.join("grok/2.0.21/turn_ends.json").exists());
    }

    #[test]
    fn synthesize_checkpoints_pins_exact_waiting_ask_cleared_pair() {
        let raw = json!({
            "adapter": "grok",
            "version": "2.0.21",
            "scenario": "ask_answered",
            "provenance": "captured",
            "citation": "docs/externals/agent-adapter/grok-reference.md (#event-catalog); Grok Build 2.0.21 live capture dated 2026-12-13.",
            "clock_epoch": "2026-12-13T00:00:00Z",
            "workspace": "/workspace/sample",
            "steps": [
                {
                    "kind": "input",
                    "offset_ms": 100,
                    "channel": {
                        "type": "hook",
                        "event": "SessionStart",
                        "payload": {
                            "cwd": "/workspace/sample",
                            "hookEventName": "session_start",
                            "permissionMode": "default",
                            "sessionId": "00000000-0000-4000-8000-000000000001",
                            "source": "new",
                            "timestamp": "2026-12-13T00:00:00.100Z",
                            "workspaceRoot": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 300,
                    "channel": {
                        "type": "hook",
                        "event": "UserPromptSubmit",
                        "payload": {
                            "cwd": "/workspace/sample",
                            "hookEventName": "user_prompt_submit",
                            "permissionMode": "default",
                            "prompt": "<PROMPT_ASK_ANSWERED_1>",
                            "promptId": "00000000-0000-4000-9000-000000000001",
                            "sessionId": "00000000-0000-4000-8000-000000000001",
                            "timestamp": "2026-12-13T00:00:00.300Z",
                            "workspaceRoot": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "hook",
                        "event": "Notification",
                        "payload": {
                            "cwd": "/workspace/sample",
                            "hookEventName": "notification",
                            "message": "Tool permission requested",
                            "notificationType": "permission_prompt",
                            "permissionMode": "default",
                            "promptId": "00000000-0000-4000-9000-000000000001",
                            "sessionId": "00000000-0000-4000-8000-000000000001",
                            "timestamp": "2026-12-13T00:00:00.500Z",
                            "workspaceRoot": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 700,
                    "channel": {
                        "type": "hook",
                        "event": "PostToolUse",
                        "payload": {
                            "cwd": "/workspace/sample",
                            "hookEventName": "post_tool_use",
                            "permissionMode": "default",
                            "sessionId": "00000000-0000-4000-8000-000000000001",
                            "timestamp": "2026-12-13T00:00:00.700Z",
                            "toolName": "run_terminal_command",
                            "toolUseId": "call-sample-1",
                            "workspaceRoot": "/workspace/sample"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 900,
                    "channel": {
                        "type": "hook",
                        "event": "Stop",
                        "payload": {
                            "backgroundTasks": [],
                            "cwd": "/workspace/sample",
                            "hookEventName": "stop",
                            "permissionMode": "default",
                            "promptId": "00000000-0000-4000-9000-000000000001",
                            "reason": "end_turn",
                            "sessionCrons": [],
                            "sessionId": "00000000-0000-4000-8000-000000000001",
                            "timestamp": "2026-12-13T00:00:00.900Z",
                            "workspaceRoot": "/workspace/sample"
                        }
                    }
                }
            ]
        });

        let mut sample: Sample = serde_json::from_value(raw).unwrap();
        synthesize_checkpoints(&mut sample).unwrap();

        let mut inputs_seen = 0usize;
        let mut checkpoints: Vec<(usize, &Checkpoint)> = Vec::new();
        for step in &sample.steps {
            match step {
                Step::Input(_) => inputs_seen += 1,
                Step::Checkpoint(cp) => checkpoints.push((inputs_seen, cp.as_ref())),
            }
        }

        let open = checkpoints
            .iter()
            .find(|(after, _)| *after == 3)
            .expect("open-ask checkpoint must land right after Notification(permission_prompt)");
        assert_eq!(open.1.status, Some(AgentStatus::Waiting));
        assert_eq!(
            open.1.open_ask,
            Some(CheckpointOpenAsk::Present {
                kind: crate::agents::lifecycle::AskKind::Permission,
                ordinal: 1,
            })
        );
        assert_eq!(open.1.retired_ask_ordinal, None);

        let retired = checkpoints
            .iter()
            .find(|(after, _)| *after == 5)
            .unwrap_or_else(|| {
                panic!("retired-ask checkpoint must land right after Stop; got {checkpoints:#?}")
            });
        assert_eq!(retired.1.status, Some(AgentStatus::Success));
        assert_eq!(retired.1.open_ask, Some(CheckpointOpenAsk::Absent));
        assert!(
            retired
                .1
                .open_ask_event
                .is_some_and(CheckpointOpenAskEvent::is_retired),
            "retired checkpoint must carry a retired open_ask_event, got {:?}",
            retired.1.open_ask_event
        );
        assert_eq!(retired.1.retired_ask_ordinal, Some(1));
        assert_eq!(
            checkpoints.len(),
            2,
            "pair witness must emit only the open and retired checkpoints: {checkpoints:#?}"
        );
    }

    #[test]
    fn synthesize_checkpoints_pins_exact_account_signed_out_pair() {
        let raw = json!({
            "adapter": "pi",
            "version": "1.9.1",
            "scenario": "signed_out",
            "provenance": "captured",
            "citation": "docs/externals/agent-adapter/pi-reference.md (#auth-file); Pi 1.9.1 live capture dated 2026-12-13.",
            "clock_epoch": "2026-12-13T00:00:00Z",
            "workspace": "/workspace/sample",
            "steps": [
                {
                    "kind": "input",
                    "offset_ms": 100,
                    "channel": {
                        "type": "file",
                        "root": "provider_home",
                        "path": "auth.json",
                        "content": "{\"anthropic\":{\"type\":\"api_key\",\"key\":\"r\"}}"
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 200,
                    "channel": {
                        "type": "hook",
                        "event": "session_start",
                        "payload": {
                            "cwd": "/workspace/sample",
                            "hook_event_name": "session_start",
                            "model": "claude-haiku-4-5",
                            "model_provider": "anthropic",
                            "provider": "anthropic",
                            "session_id": "00000000-0000-4000-8000-000000000001"
                        }
                    }
                },
                {
                    "kind": "input",
                    "offset_ms": 500,
                    "channel": {
                        "type": "file",
                        "root": "provider_home",
                        "path": "auth.json",
                        "content": "{}"
                    }
                }
            ]
        });

        let mut sample: Sample = serde_json::from_value(raw).unwrap();
        synthesize_checkpoints(&mut sample).unwrap();

        let mut inputs_seen = 0usize;
        let mut checkpoints: Vec<(usize, &Checkpoint)> = Vec::new();
        for step in &sample.steps {
            match step {
                Step::Input(_) => inputs_seen += 1,
                Step::Checkpoint(cp) => checkpoints.push((inputs_seen, cp.as_ref())),
            }
        }

        assert_eq!(
            checkpoints.len(),
            2,
            "signed_out pair witness must synthesize exactly two checkpoints: {checkpoints:#?}"
        );
        assert_eq!(checkpoints[0].0, 2);
        assert_eq!(
            checkpoints[0].1.account_login,
            Some(crate::agents::samples::CheckpointAccountLogin {
                status: CheckpointAccountStatus::LoggedIn,
                panel_present: true,
                panel_logged_in: true,
            })
        );
        assert_eq!(checkpoints[1].0, 3);
        assert_eq!(
            checkpoints[1].1.account_login,
            Some(crate::agents::samples::CheckpointAccountLogin {
                status: CheckpointAccountStatus::LoggedOut,
                panel_present: true,
                panel_logged_in: false,
            })
        );
    }
}
