//! Resumable Claude transcript fold for session-cumulative usage, cache-write retention, and
//! the main conversation's latest recorded request, plus the resting-turn scan that lands an
//! interruption, a turn death or a turn-ending denial with no status line or mod to trigger it.

use std::fs;
use std::path::{Path, PathBuf};

use super::spend::{ClaudeSpendState, claude_config_dirs_from, parse_claude_spend_with_retention};
use super::statusline::{self, RestingTurnOutcome};
use super::{
    TranscriptUsageScope, TranscriptUsageSource, managed_pricing, read_transcript_tail_with_status,
    usage_from_tail_or_retry,
};
use crate::agents::pricing;
use crate::agents::spending::SpendUpdate;
use crate::agents::{
    AgentTokenUsage, FieldPatch, LocalContextPatch, LocalContextRefresh, LocalContextRefreshCtx,
    LocalSpendFold, LocalTokenPatch, TranscriptStat, TurnSettle, TurnSettleOutcome,
};

pub(super) fn refresh(ctx: &LocalContextRefreshCtx<'_>) -> Option<LocalContextRefresh> {
    let path = existing_path(ctx.current_transcript_path)
        .or_else(|| existing_path(ctx.prior_transcript_path))
        .or_else(|| {
            find_session_transcript_under(&claude_config_dirs_from(ctx.login_env), ctx.agent_id)
        })?;
    let stat = TranscriptStat::from_path(&path)?;
    let reuses_prior_path = ctx.prior_transcript_path.map(Path::new) == Some(path.as_path());
    let prior_fold = reuses_prior_path.then_some(ctx.prior_spend_fold).flatten();
    let mut fold = LocalSpendFold::resume(prior_fold, stat.len);
    let mut restarted = prior_fold != Some(&fold);
    if reuses_prior_path
        && ctx
            .prior_transcript_stat
            .is_some_and(|prior| *prior == stat)
        && prior_fold == Some(&fold)
    {
        return None;
    }

    let prices = pricing::cached_book(ctx.shared_pricing_cache_path);
    let (prices, pricing_fingerprint) = managed_pricing::overlay_with_fingerprint(&prices);
    if !restarted
        && fold
            .cursor
            .state_as::<ClaudeSpendState>()
            .pricing_fingerprint
            != pricing_fingerprint
    {
        fold = LocalSpendFold::default();
        restarted = true;
    }
    let (parsed, tail) = parse_claude_spend_with_retention(
        &path,
        Some(&fold.cursor),
        &prices,
        pricing_fingerprint,
        true,
    );
    let read_ok = parsed.read_error.is_none();
    let restarted = (restarted || parsed.update == SpendUpdate::Rewritten) && read_ok;
    if parsed.update == SpendUpdate::Rewritten {
        fold = LocalSpendFold::default();
    }
    fold.absorb(&parsed.entries);
    fold.cursor = parsed.cursor;
    let tokens = if read_ok {
        fold.session_usage()
            .map_or(LocalTokenPatch::Keep, |session_usage| {
                LocalTokenPatch::PreserveEstablished(Some(AgentTokenUsage {
                    session_usage: Some(session_usage),
                    ..AgentTokenUsage::default()
                }))
            })
    } else {
        LocalTokenPatch::Keep
    };
    let transcript_tail = read_transcript_tail_with_status(&path);
    let usage = transcript_tail
        .as_ref()
        .map(|tail| usage_from_tail_or_retry(&path, tail, TranscriptUsageScope::Root))
        .unwrap_or_default();
    let (settle, turn_error) = match transcript_tail
        .as_ref()
        .and_then(|tail| statusline::detect_resting_turn(&tail.text))
    {
        Some(RestingTurnOutcome::Interrupted(at)) => (
            FieldPatch::Set(TurnSettle::new(at, TurnSettleOutcome::Interrupted)),
            FieldPatch::Keep,
        ),
        Some(RestingTurnOutcome::Died(error)) => (FieldPatch::Keep, FieldPatch::Set(error)),
        None => (FieldPatch::Keep, FieldPatch::Keep),
    };

    Some(LocalContextRefresh {
        context: LocalContextPatch {
            fast: usage.fast.map_or(FieldPatch::Keep, FieldPatch::Set),
            tokens,
            post_compaction_tokens: match usage.source {
                TranscriptUsageSource::Boundary => usage
                    .total_tokens
                    .map_or(FieldPatch::Clear, FieldPatch::Set),
                TranscriptUsageSource::Usage | TranscriptUsageSource::Fresh => FieldPatch::Clear,
                TranscriptUsageSource::Unknown => FieldPatch::Keep,
            },
            last_cache_write: restartable_patch(tail.last_cache_write, restarted),
            recorded_request_at: match tail.last_request_at {
                Some(latest) => latest.map_or(FieldPatch::Clear, FieldPatch::Set),
                None => restartable_patch(None, restarted),
            },
            settle,
            turn_error,
            markers_advance: true,
            ..LocalContextPatch::default()
        },
        transcript_path: Some(path.to_string_lossy().into_owned()),
        // A failed read leaves the stat unread and the stored fold intact,
        // so the next tick retries.
        transcript_stat: read_ok.then_some(stat),
        spend_fold: if read_ok {
            FieldPatch::Set(fold)
        } else {
            FieldPatch::Keep
        },
        model_context_limits_key: None,
    })
}

/// A value the suffix read saw replaces the stored one; a restarted read that saw none
/// clears it, since it described a transcript that is gone; otherwise the stored one stands.
fn restartable_patch<T>(seen: Option<T>, restarted: bool) -> FieldPatch<T> {
    match seen {
        Some(value) => FieldPatch::Set(value),
        None if restarted => FieldPatch::Clear,
        None => FieldPatch::Keep,
    }
}

fn existing_path(path: Option<&str>) -> Option<PathBuf> {
    let path = PathBuf::from(path?);
    path.is_file().then_some(path)
}

pub(super) fn find_session_transcript_under(
    config_dirs: &[PathBuf],
    session_id: &str,
) -> Option<PathBuf> {
    let file_name = format!("{}.jsonl", session_id.trim());
    if session_id.trim().is_empty() {
        return None;
    }
    config_dirs
        .iter()
        .filter_map(|config_dir| fs::read_dir(config_dir.join("projects")).ok())
        .flat_map(|projects| projects.filter_map(Result::ok))
        .filter_map(|project| {
            let path = project.path().join(&file_name);
            let metadata = fs::metadata(&path).ok()?;
            metadata
                .is_file()
                .then_some((metadata.modified().ok(), path))
        })
        .max_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)))
        .map(|(_, path)| path)
}
