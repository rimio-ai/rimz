use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use syn::ext::IdentExt;

mod comments;
mod trust;

use crate::source_files::tracked_text_files;

fn is_agent_spend_parser_path(path: &Path, agents_root: &Path) -> bool {
    if !path.starts_with(agents_root) {
        return false;
    }
    if matches!(
        path.file_name().and_then(OsStr::to_str),
        Some("spend.rs" | "transcript_fs.rs")
    ) {
        return true;
    }
    let Ok(relative) = path.strip_prefix(agents_root) else {
        return false;
    };
    if relative == Path::new("adapters/plugin/probes.rs") {
        return true;
    }
    relative
        .components()
        .any(|component| component.as_os_str() == OsStr::new("spend"))
}

/// Architectural-invariant greps. Defense in depth: these are shallow string
/// matches, so an aliased import or a macro-generated name will bypass.
/// Treat them as a low-cost trip-wire that pairs with code review and the
/// type system; do not rely on them as the sole enforcement of any rule.
///
/// Each entry is `(needle, allow_predicate, message)`. The needle is split
/// across `concat!` calls so this file does not itself trip its own greps.
pub(crate) fn invariants(root: &Path) -> Result<()> {
    let files = tracked_text_files(root)?;
    ensure_banned_imports(root, &files)?;
    ensure_classed_paths(root, &files)?;
    ensure_thin_park_image(root)?;
    ensure_mcp_calls_run_in_process(root, &files)?;
    ensure_hook_stdio(root, &files)?;
    ensure_child_env_resets(root, &files)?;
    ensure_normalized_agent_process_decisions(root, &files)?;
    ensure_private_agent_adapter_boundary(root, &files)?;
    ensure_adapter_kinds_stay_typed(root, &files)?;
    ensure_sidebar_renderer_boundaries(root, &files)?;
    ensure_spend_parser_boundaries(root, &files)?;
    ensure_spending_walker_ownership(root, &files)?;
    ensure_agents_do_not_depend_on_sidebar(root, &files)?;
    ensure_support_report_confined_to_reporting(root, &files)?;
    ensure_sidebar_library_boundaries(root, &files)?;
    ensure_plan_owns_resume_argv(root, &files)?;
    ensure_sidebar_enrich_projection_only(root, &files)?;
    ensure_sidebar_fold_caller_state(root, &files)?;
    ensure_no_zellij_runtime_list_panes(root, &files)?;
    ensure_zellij_actions_name_the_session(root, &files)?;
    ensure_sidebar_event_log_reads_through_rollup(root, &files)?;
    ensure_no_display_agent_kind_decisions(root, &files)?;
    ensure_snapshot_json_writes_stay_in_produce(root, &files)?;
    ensure_snapshot_projection_stays_quiet(root, &files)?;
    ensure_diag_writes_stay_in_diag(root, &files)?;
    ensure_provider_homes_resolve_from_login_env(root, &files)?;
    ensure_library_path_invariants(root, &files)?;
    ensure_provider_files_follow_symlinks(root, &files)?;
    ensure_sidebar_enrich_folds_before_live_panes(root)?;
    ensure_card_admission_predicate(root)?;
    ensure_config_template_sections(root)?;
    ensure_sidebar_render_runtime_uses_snapshot_clock(root, &files)?;
    ensure_image_permit_minted_only_by_host(root, &files)?;
    ensure_sidebar_loop_runtime_uses_driver_clock(root, &files)?;
    ensure_no_hardcoded_ui_colors(root, &files)?;
    ensure_cli_color_provenance(root, &files)?;
    ensure_brand_resolution_single_home(root, &files)?;
    ensure_no_hardcoded_glyphs(root, &files)?;
    ensure_presence_plugin_vendored(root)?;
    ensure_store_durability(root, &files)?;
    ensure_participant_identity(root, &files)?;
    ensure_room_creators(root, &files)?;
    ensure_integration_fixture_home(root, &files)?;
    ensure_rimz_block_registry(root, &files)?;
    ensure_no_core_pane_auto_use(root, &files)?;
    ensure_pane_writes_wake_first(root, &files)?;
    ensure_managed_tmux_endpoint(root, &files)?;
    ensure_rolling_release_is_single_writer(root)?;
    ensure_stable_release_dispatches_docs(root)?;
    ensure_inline_tests_stay_small(&files)?;
    ensure_deep_journeys_name_their_backend(root)?;
    trust::ensure_trust_covers_repo_inputs(root, &files)?;
    trust::ensure_trust_review_surfaces_show_privilege(root)?;
    comments::ensure_no_disallowed_comments(root, &files)?;
    Ok(())
}

/// Non-forwarded MCP tool calls run in the server's own process; the seven
/// forwarded launch-bearing tools run through `rimz mcp run-one`, either via
/// `RIMZ_HOST_RELAY` socket I/O inside a mount view or as a child spawned by
/// `Tools::run_host_one_shot` on the host. `mcp` speaks the protocol and
/// reaches RimZ code only through the runner it is handed, so it and its CLI
/// entry never open a store, load config, or resolve a room; and `mcp_tools`,
/// which runs or dispatches the calls, never writes stdout, the protocol
/// channel, and never ends the process.
fn ensure_mcp_calls_run_in_process(root: &Path, files: &[PathBuf]) -> Result<()> {
    let module = root.join("crates/rimz/src/mcp");
    let cli = root.join("crates/rimz/src/cli/mcp.rs");
    let tools = root.join("crates/rimz/src/mcp_tools");
    for path in files
        .iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
    {
        let banned: &[&str] = if path.starts_with(&module) || **path == cli {
            &[
                concat!("Store", "::"),
                concat!("open_", "store("),
                concat!("crate::", "store"),
                concat!("rimz::", "store"),
                concat!("crate::", "config"),
                concat!("rimz::", "config"),
                concat!("Machine", "Config"),
                concat!("crate::", "workspace"),
                concat!("rimz::", "workspace"),
                concat!("Workspace", "Resolver"),
            ]
        } else if path.starts_with(&tools) {
            &[
                concat!(" print", "!("),
                concat!("(print", "!("),
                concat!(" println", "!("),
                concat!("(println", "!("),
                concat!("process::", "exit("),
                concat!("process::", "abort("),
            ]
        } else {
            continue;
        };
        let source = fs::read_to_string(path)
            .with_context(|| format!("read MCP server source {}", path.display()))?;
        let spawns_checked = **path != cli;
        let admitted: Vec<std::ops::RangeInclusive<usize>> = [
            ("crates/rimz/src/mcp/server.rs", "replace"),
            ("crates/rimz/src/mcp_tools/mod.rs", "restore_parent_env"),
            ("crates/rimz/src/mcp_tools/mod.rs", "run_host_one_shot"),
        ]
        .into_iter()
        .filter(|(file, _)| root.join(file) == **path)
        .filter_map(|(_, name)| function_lines(&source, name))
        .collect();
        for (line_number, line) in lines_outside_inline_tests(&source) {
            let line = format!(" {line}");
            let banned_hit = banned
                .iter()
                .copied()
                .find(|entry| line.contains(entry))
                .or_else(|| {
                    (path.starts_with(&tools) && contains_stdout_call(&line))
                        .then_some(concat!("stdout", "("))
                });
            if let Some(entry) = banned_hit {
                bail!(
                    "{}:{line_number}: the MCP server reaches RimZ through its runner alone \
                     and its tools must not reach `{}`",
                    path.display(),
                    entry.trim_start_matches([' ', '('])
                );
            }
            if !spawns_checked || admitted.iter().any(|lines| lines.contains(&line_number)) {
                continue;
            }
            if let Some(entry) = [
                concat!("Command", "::new("),
                concat!("child_process", "::command("),
                concat!("rimz", "_exe("),
                concat!("current", "_exe("),
                concat!(".ex", "ec("),
            ]
            .iter()
            .find(|entry| line.contains(*entry))
            {
                bail!(
                    "{}:{line_number}: only `Server::replace`, `restore_parent_env`, and \
                     `Tools::run_host_one_shot` may spawn or exec `rimz`, and `{entry}` is \
                     outside them",
                    path.display()
                );
            }
        }
    }
    Ok(())
}

fn contains_stdout_call(line: &str) -> bool {
    line.match_indices(concat!("stdout", "("))
        .any(|(index, _)| !line[..index].ends_with('.'))
}

/// The lines of the function or method `name` in `source`, when it parses and has one.
fn function_lines(source: &str, name: &str) -> Option<std::ops::RangeInclusive<usize>> {
    use syn::spanned::Spanned;

    let file = syn::parse_file(source).ok()?;
    let span = file.items.iter().find_map(|item| match item {
        syn::Item::Fn(function) if function.sig.ident == name => Some(function.span()),
        syn::Item::Impl(block) => block.items.iter().find_map(|method| match method {
            syn::ImplItem::Fn(method) if method.sig.ident == name => Some(method.span()),
            _ => None,
        }),
        _ => None,
    })?;
    Some(span.start().line..=span.end().line)
}

fn ensure_thin_park_image(root: &Path) -> Result<()> {
    use syn::spanned::Spanned;

    for relative in [
        "crates/rimz/src/cli/agents_cmd/exec/supervisor.rs",
        "crates/rimz/src/harness/parent_watch.rs",
        "crates/rimz/src/child_process.rs",
        "crates/rimz/src/store/follow.rs",
    ] {
        let path = root.join(relative);
        let source = fs::read_to_string(&path)
            .with_context(|| format!("read thin-park source {}", path.display()))?;
        // EventFollower::open keeps its fold; LaunchTail and shared readers may not fold.
        let exempt = if relative.ends_with("/follow.rs") {
            syn::parse_file(&source)?.items.into_iter().find_map(|item| {
                let syn::Item::Impl(item) = item else {
                    return None;
                };
                if !matches!(item.self_ty.as_ref(), syn::Type::Path(ty) if ty.path.is_ident("EventFollower")) {
                    return None;
                }
                item.items.iter().find_map(|method| match method {
                    syn::ImplItem::Fn(method) if method.sig.ident == "open" => {
                        Some(method.span().start().line..=method.span().end().line)
                    }
                    _ => None,
                })
            })
        } else {
            None
        };
        for (line_number, line) in lines_outside_inline_tests(&source) {
            if exempt
                .as_ref()
                .is_some_and(|range| range.contains(&line_number))
            {
                continue;
            }
            if [
                concat!("Store::", "open"),
                concat!("open_", "store("),
                concat!("runtime_", "projection("),
                concat!("snapshot_", "cached("),
                concat!("Ctx::", "for_workspace("),
                concat!("catch_up_", "rollup("),
                concat!("lifecycle_follow_", "seed("),
            ]
            .iter()
            .any(|entry| line.contains(entry))
            {
                bail!(
                    "{}:{line_number}: thin park must not open or fold a store",
                    path.display()
                );
            }
        }
    }
    Ok(())
}

fn ensure_classed_paths(root: &Path, files: &[PathBuf]) -> Result<()> {
    let src = root.join("crates/rimz/src");
    // These roots are provider trees, host skill directories, and sandbox views,
    // not room state or runtime roots.
    let non_room_roots = [
        ("agents/spending/discovery.rs", "tree.root.join("),
        ("agents/spending/discovery.rs", "self.root.join("),
        (
            "agents/spending/discovery.rs",
            "tree.declaration.root.join(",
        ),
        ("agents/skill_links.rs", "plan.root.join("),
        ("sandbox/mod.rs", "view.root.join("),
    ];
    let owner = src.join("disk/paths.rs");
    for path in files {
        if !path.starts_with(&src)
            || path.starts_with(src.join("testkit"))
            || is_test_source_path(root, path)
        {
            continue;
        }
        let source = fs::read_to_string(path)?;
        for (line_number, line) in lines_outside_inline_tests(&source) {
            let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
            if path == &owner {
                if compact.contains("self.root.join(") {
                    bail!(
                        "{}:{line_number}: room paths must be built under their lifetime class \
                         directory",
                        path.display()
                    );
                }
                continue;
            }
            if non_room_roots.iter().any(|(relative, expression)| {
                path == &src.join(relative) && compact.contains(expression)
            }) {
                continue;
            }
            if [".root.join(", ".runtime_root.join(", ".rimz_root.join("]
                .iter()
                .any(|needle| compact.contains(needle))
            {
                bail!(
                    "{}:{line_number}: room paths must be built in disk/paths.rs",
                    path.display()
                );
            }
        }
    }
    Ok(())
}

fn ensure_plan_owns_resume_argv(root: &Path, files: &[PathBuf]) -> Result<()> {
    let plan = root.join("crates/rimz/src/harness/plan.rs");
    ensure_no_match(
        files,
        concat!("harness", "::", "resume"),
        |path| path != plan,
        "launch planner must not import resume planning",
    )
}

fn ensure_stable_release_dispatches_docs(root: &Path) -> Result<()> {
    let path = root.join(".github/workflows/release.yml");
    let source = fs::read_to_string(&path)
        .with_context(|| format!("read release workflow {}", path.display()))?;
    let publish = source.find("      - name: Publish GitHub release assets");
    let dispatch = source.find(
        r#"      - name: Dispatch stable docs sync
        if: ${{ github.event_name == 'push' }}
        env:
          GH_TOKEN: ${{ secrets.RIMZ_DOCS_DISPATCH }}
        run: gh api repos/rimio-ai/rimz-docs/dispatches -f event_type=release-published"#,
    );
    if !matches!((publish, dispatch), (Some(publish), Some(dispatch)) if publish < dispatch) {
        bail!(
            "stable releases must dispatch release-published to rimio-ai/rimz-docs after publication"
        );
    }
    Ok(())
}

fn ensure_rolling_release_is_single_writer(root: &Path) -> Result<()> {
    let path = root.join(".github/workflows/release.yml");
    let source = fs::read_to_string(&path)
        .with_context(|| format!("read release workflow {}", path.display()))?;
    let freshness_gate = "github.event.workflow_run.head_sha == github.sha";
    let rolling_lane =
        "group: release-${{ github.event_name == 'push' && github.ref || 'latest-main' }}";
    if !source.contains(freshness_gate)
        || !source.contains(rolling_lane)
        || !source.contains("cancel-in-progress: false")
    {
        bail!(
            "rolling releases must reject stale CI completions and serialize latest-main publication without cancelling active uploads"
        );
    }
    Ok(())
}

/// Every managed tmux command addresses the RimZ-owned socket.
///
/// A bare `tmux` argv inherits the user's default server, where RimZ owns no
/// session and where its server-global options and root key bindings would
/// land on the user's own rooms. `mux::tmux::managed_cmd` is the seam for
/// readers outside the backend.
fn ensure_managed_tmux_endpoint(root: &Path, files: &[PathBuf]) -> Result<()> {
    let src_root = root.join("crates/rimz/src");
    // `tmux.rs` builds the managed argv; `presence.rs` spawns the control
    // client with its own explicit `-S`; `uninstall.rs` deliberately asks the
    // ambient server "which session am I in", which must follow `$TMUX`.
    let exempt = [
        src_root.join("mux/tmux.rs"),
        src_root.join("mux/tmux/presence.rs"),
        src_root.join("cli/uninstall.rs"),
    ];
    let mut violations = Vec::new();
    for path in files {
        if !path.starts_with(&src_root)
            || exempt.iter().any(|allowed| path == allowed)
            || is_test_source_path(root, path)
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for (idx, line) in lines_outside_inline_tests(&text) {
            if line.contains(r#"CommandSpec::new("tmux")"#)
                || line.contains(r#"Command::new("tmux")"#)
            {
                violations.push(format!("{}:{}: {}", path.display(), idx, line.trim()));
            }
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "tmux commands must address the RimZ-owned server; use `mux::tmux::managed_cmd()` \
         instead of a bare `tmux` argv:\n{}",
        violations.join("\n")
    );
}

fn ensure_private_agent_adapter_boundary(root: &Path, files: &[PathBuf]) -> Result<()> {
    let crate_root = root.join("crates/rimz");
    let agents_root = crate_root.join("src/agents");
    let provider_names = [
        "amp",
        "antigravity",
        "claude",
        "codex",
        "copilot",
        "deepseek",
        "droid",
        "grok",
        "hermes",
        "kimi",
        "kiro",
        "minimax",
        "muse",
        "omp",
        "opencode",
        "pi",
        "qwen",
        "qoder",
    ];
    let concrete_types = [
        "AmpAdapter",
        "AntigravityAdapter",
        "ClaudeAdapter",
        "CodexAdapter",
        "CopilotAdapter",
        "DeepSeekAdapter",
        "DroidAdapter",
        "GrokAdapter",
        "HermesAdapter",
        "KimiAdapter",
        "KiroAdapter",
        "MiniMaxAdapter",
        "MuseAdapter",
        "OmpAdapter",
        "OpencodeAdapter",
        "PiAdapter",
        "QwenAdapter",
        "QoderAdapter",
    ];
    let removed_api = [
        concat!("Agent", "Adapter"),
        concat!("Agent", "Descriptor"),
        concat!("Decoded", "Hook"),
        concat!("Integration", "Coverage"),
        concat!("Lifecycle", "Coverage"),
    ];
    let mut offenders = Vec::new();
    for path in files.iter().filter(|path| {
        path.starts_with(&crate_root)
            && path.extension().and_then(OsStr::to_str) == Some("rs")
            && !path.starts_with(&agents_root)
    }) {
        let source = fs::read_to_string(path)
            .with_context(|| format!("read invariant source {}", path.display()))?;
        let code = code_without_comments(&source);
        let private_path = code.contains(concat!("agents", "::adapters"))
            || provider_names
                .iter()
                .any(|provider| code.contains(&format!("agents::{provider}::")));
        let concrete_type = concrete_types.iter().any(|name| code.contains(name));
        let removed = removed_api.iter().any(|name| code.contains(name));
        if private_path || concrete_type || removed {
            offenders.push(path.display().to_string());
        }
    }
    if !offenders.is_empty() {
        bail!(
            "agent consumers must resolve AgentDefinition and use provider-neutral services\n{}",
            offenders.join("\n")
        );
    }
    Ok(())
}

fn ensure_adapter_kinds_stay_typed(root: &Path, files: &[PathBuf]) -> Result<()> {
    const PINS: &[&str] = &[
        "crates/rimz/src/cli/supervised.rs",
        "crates/rimz/src/cli/supervised/run.rs",
        "crates/rimz/src/hook_drain/lifecycle",
    ];
    let pinned: Vec<PathBuf> = PINS.iter().map(|relative| root.join(relative)).collect();
    let in_scope = |path: &Path| {
        path.extension().and_then(OsStr::to_str) == Some("rs")
            && pinned.iter().any(|pin| path.starts_with(pin))
    };
    ensure_pinned_paths_exist(
        root,
        files,
        "ensure_adapter_kinds_stay_typed",
        PINS,
        in_scope,
    )?;
    let mut offenders = Vec::new();
    for path in files.iter().filter(|path| in_scope(path)) {
        let source = fs::read_to_string(path)
            .with_context(|| format!("read invariant source {}", path.display()))?;
        let compact = code_without_comments(&source)
            .chars()
            .filter(|character| !character.is_whitespace())
            .collect::<String>();
        let mut remainder = compact.as_str();
        let needle = concat!("AgentKind", "::new_unchecked(");
        while let Some((_, suffix)) = remainder.split_once(needle) {
            let statement = suffix
                .split_once(';')
                .map_or(suffix, |(statement, _)| statement);
            if statement.contains(".spec().kind") {
                offenders.push(path.display().to_string());
                break;
            }
            remainder = suffix;
        }
    }
    if !offenders.is_empty() {
        bail!(
            "agent definitions expose typed kind_id(); keep unchecked kinds at open-set wire boundaries\n{}",
            offenders.join("\n")
        );
    }
    Ok(())
}

fn ensure_agents_do_not_depend_on_sidebar(root: &Path, files: &[PathBuf]) -> Result<()> {
    let agents = root.join("crates/rimz/src/agents");
    let needle = concat!("crate", "::sidebar");
    let mut offenders = Vec::new();
    for path in files
        .iter()
        .filter(|path| path.starts_with(&agents) && !is_test_source_path(root, path))
    {
        let source = fs::read_to_string(path)
            .with_context(|| format!("read invariant source {}", path.display()))?;
        if code_without_comments(&source).contains(needle) {
            offenders.push(path.display().to_string());
        }
    }
    if !offenders.is_empty() {
        bail!(
            "agent domain must not depend on sidebar code; project inputs flow into agents::spending\n{}",
            offenders.join("\n")
        );
    }
    Ok(())
}

fn for_each_comment(source: &str, mut visit: impl FnMut(usize, usize)) {
    let bytes = source.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let comment_end = match (bytes[at], bytes.get(at + 1)) {
            (b'/', Some(b'/')) => source[at..].find('\n').map_or(bytes.len(), |eol| at + eol),
            (b'/', Some(b'*')) => block_comment_end(bytes, at),
            (b'"', _) => {
                at = string_end(bytes, at);
                continue;
            }
            (b'r', _) => {
                at = raw_string_end(bytes, at).unwrap_or(at + 1);
                continue;
            }
            (b'\'', _) => {
                at = char_literal_end(source, at);
                continue;
            }
            _ => {
                at += 1;
                continue;
            }
        };
        visit(at, comment_end);
        at = comment_end;
    }
}

/// `source` with its comments removed and every line break kept, so line numbers hold. String,
/// raw string, and char literals stay whole: a `//` or `/*` inside one opens no comment.
fn code_without_comments(source: &str) -> String {
    let mut code = String::with_capacity(source.len());
    let mut kept = 0;
    for_each_comment(source, |start, end| {
        code.push_str(&source[kept..start]);
        code.extend(source[start..end].matches('\n'));
        kept = end;
    });
    code.push_str(&source[kept..]);
    code
}

/// The end of the block comment opening at `start`. Block comments nest.
fn block_comment_end(bytes: &[u8], start: usize) -> usize {
    let mut depth = 0_usize;
    let mut at = start;
    while at < bytes.len() {
        match (bytes[at], bytes.get(at + 1)) {
            (b'/', Some(b'*')) => {
                depth += 1;
                at += 2;
            }
            (b'*', Some(b'/')) => {
                depth -= 1;
                at += 2;
                if depth == 0 {
                    return at;
                }
            }
            _ => at += 1,
        }
    }
    bytes.len()
}

/// The end of the string literal whose opening quote is at `start`.
fn string_end(bytes: &[u8], start: usize) -> usize {
    let mut at = start + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => return at + 1,
            _ => at += 1,
        }
    }
    bytes.len()
}

/// The end of the raw string literal whose `r` is at `start`, when one starts there.
fn raw_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let is_ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let before = &bytes[..start];
    let starts_token = match before {
        [] => true,
        [.., b'b' | b'c'] => before.len() == 1 || !is_ident(before[before.len() - 2]),
        [.., last] => !is_ident(*last),
    };
    if !starts_token {
        return None;
    }
    let hashes = bytes[start + 1..]
        .iter()
        .take_while(|byte| **byte == b'#')
        .count();
    let body = start + 1 + hashes;
    if bytes.get(body) != Some(&b'"') {
        return None;
    }
    let mut at = body + 1;
    while at < bytes.len() {
        if bytes[at] == b'"' {
            let closing = bytes[at + 1..]
                .iter()
                .take_while(|byte| **byte == b'#')
                .count();
            if closing >= hashes {
                return Some(at + 1 + hashes);
            }
        }
        at += 1;
    }
    Some(bytes.len())
}

/// The end of the char literal whose opening quote is at `start`, or of the quote alone when it
/// opens a lifetime or a label.
fn char_literal_end(source: &str, start: usize) -> usize {
    let rest = &source[start + 1..];
    if rest.starts_with('\\') {
        return rest
            .char_indices()
            .skip(2)
            .find(|(_, ch)| *ch == '\'')
            .map_or(source.len(), |(quote, _)| start + 1 + quote + 1);
    }
    match rest.chars().next() {
        Some(ch) if rest[ch.len_utf8()..].starts_with('\'') => start + 1 + ch.len_utf8() + 1,
        _ => start + 1,
    }
}

fn ensure_normalized_agent_process_decisions(root: &Path, files: &[PathBuf]) -> Result<()> {
    const PINS: &[&str] = &[
        "crates/rimz/src/cli/hooks.rs",
        "crates/rimz/src/hook_drain/apply.rs",
        "crates/rimz/src/hook_drain/owner.rs",
        "crates/rimz/src/proc/pane_probe.rs",
    ];
    let consumers: Vec<PathBuf> = PINS.iter().map(|relative| root.join(relative)).collect();
    let in_scope = |path: &Path| {
        path.extension().and_then(OsStr::to_str) == Some("rs")
            && consumers.iter().any(|consumer| path.starts_with(consumer))
    };
    ensure_pinned_paths_exist(
        root,
        files,
        "ensure_normalized_agent_process_decisions",
        PINS,
        in_scope,
    )?;
    for provider in ["claude", "codex", "droid"] {
        let needle = format!("agents::{provider}::");
        ensure_no_match(
            files,
            &needle,
            |path| !in_scope(path),
            "generic hook and process consumers must use normalized adapter or registry decisions",
        )?;
    }
    Ok(())
}

fn ensure_spending_walker_ownership(root: &Path, files: &[PathBuf]) -> Result<()> {
    let sidebar = root.join("crates/rimz/src/sidebar");
    let sidebar_pane = root.join("crates/rimz/src/sidebar_pane");
    let held_stats = root.join("crates/rimz/src/cli/stats/hold.rs");
    ensure_no_match(
        files,
        concat!("SpendingWalker", "::new"),
        |path| {
            let sidebar_test = path.starts_with(&sidebar)
                && path.file_name().and_then(OsStr::to_str) == Some("tests.rs");
            (!path.starts_with(&sidebar) || sidebar_test)
                && !path.starts_with(&sidebar_pane)
                && path != held_stats.as_path()
        },
        "sidebar data/render planes and held-stats code must use the elected spending service; a sidebar unit test may construct one only in a module's sibling `tests.rs`, so move the whole inline `mod tests` there",
    )
}

fn is_docs_or_xtask(root: &Path, path: &Path) -> bool {
    path.starts_with(root.join("docs"))
        || path.starts_with(root.join("xtask"))
        || path.extension().and_then(OsStr::to_str) == Some("md")
}

fn ensure_banned_imports(root: &Path, files: &[PathBuf]) -> Result<()> {
    for (needle, message) in [
        (
            concat!("chrono", "::"),
            "workspace crates must use jiff, not chrono",
        ),
        (
            concat!("bytes", "::"),
            "workspace crates must not import bytes",
        ),
        (
            concat!("tokio_util", "::"),
            "workspace crates must not import tokio_util",
        ),
    ] {
        ensure_no_match(files, needle, |path| is_docs_or_xtask(root, path), message)?;
    }
    Ok(())
}

fn ensure_child_env_resets(root: &Path, files: &[PathBuf]) -> Result<()> {
    let source = root.join("crates/rimz/src");
    ensure_no_match(
        files,
        concat!("env_", "clear("),
        |path| {
            !path.starts_with(&source)
                || path == source.join("child_process.rs")
                || is_test_source_path(root, path)
                || path.extension().and_then(OsStr::to_str) == Some("md")
        },
        "child environment resets must use the coverage-preserving child_process helper",
    )
}

fn ensure_hook_stdio(root: &Path, files: &[PathBuf]) -> Result<()> {
    ensure_no_match(
        files,
        concat!("Stdio", "::", "inherit"),
        |path| {
            path.starts_with(root.join("xtask"))
                || path.extension().and_then(OsStr::to_str) == Some("md")
        },
        "hook subprocess paths must not inherit stdio",
    )
}

fn ensure_sidebar_renderer_boundaries(root: &Path, files: &[PathBuf]) -> Result<()> {
    for needle in [
        "rimz::disk::atomic",
        "crate::disk::atomic",
        "rimz::store::writer",
        "crate::store::writer",
    ] {
        ensure_no_match(
            files,
            needle,
            |path| {
                !path.starts_with(root.join("crates/rimz/src/sidebar_pane"))
                    || path.starts_with(root.join("xtask"))
            },
            "sidebar renderer must not import store writer APIs",
        )?;
    }
    Ok(())
}

fn ensure_spend_parser_boundaries(root: &Path, files: &[PathBuf]) -> Result<()> {
    let agents_root = root.join("crates/rimz/src/agents");
    for needle in [
        concat!("::", "atomic"),
        concat!("atomic", "::"),
        concat!("::", "run_wake"),
        concat!("run_wake", "::"),
        "wake_run",
        concat!("::", "broker"),
        concat!("broker", "::"),
    ] {
        ensure_no_match(
            files,
            needle,
            |path| !is_agent_spend_parser_path(path, &agents_root),
            "adapter spend parsers are read-only: no store writes, run-wake, or broker imports",
        )?;
    }
    Ok(())
}

const SIDEBAR_GRAPH_READ_ONLY: &str =
    "sidebar graph is read-only on the store: no writer, run-wake, or broker imports";

const SIDEBAR_GRAPH_NEEDLES: [&str; 6] = [
    concat!("store", "::", "writer"),
    concat!("::", "run_wake"),
    concat!("run_wake", "::"),
    "wake_run",
    concat!("::", "broker"),
    concat!("broker", "::"),
];

/// Harness files the sidebar graph reaches that carry a banned name in
/// production code. Each is a finding of its own, left for its own change: the
/// gate walks through these files and searches the rest of the graph.
const SIDEBAR_GRAPH_EXEMPT: [(&str, &str); 4] = [
    (
        "crates/rimz/src/harness/ancestry.rs",
        "adds a method to the store writer's launch login type",
    ),
    (
        "crates/rimz/src/harness/assist_log.rs",
        "takes the store writer's launch identity type",
    ),
    (
        "crates/rimz/src/harness/run.rs",
        "carries the store writer's launch login and calls both run-wake senders",
    ),
    (
        "crates/rimz/src/harness/run/peer.rs",
        "imports the store writer's delivery ack match and calls the run-wake sender",
    ),
];

fn ensure_sidebar_library_boundaries(root: &Path, files: &[PathBuf]) -> Result<()> {
    ensure_sidebar_graph_read_only(root, files, &SIDEBAR_GRAPH_EXEMPT)
}

/// Searches `sidebar/` and `wakeup/`, and every harness file their production
/// code imports, directly or through other harness files (see
/// `sidebar_graph_harness_files`). A reached harness file is searched outside
/// its inline tests. An `exempt` file, given with the reason it is exempt, is
/// walked through but not searched, and must stay reached and keep a needle.
fn ensure_sidebar_graph_read_only(
    root: &Path,
    files: &[PathBuf],
    exempt: &[(&str, &str)],
) -> Result<()> {
    let sidebar_root = root.join("crates/rimz/src/sidebar");
    let wakeup_root = root.join("crates/rimz/src/wakeup");
    for needle in SIDEBAR_GRAPH_NEEDLES {
        ensure_no_match(
            files,
            needle,
            |path| !path.starts_with(&sidebar_root) && !path.starts_with(&wakeup_root),
            SIDEBAR_GRAPH_READ_ONLY,
        )?;
    }
    let reached = sidebar_graph_harness_files(root)?;
    let mut violations = exempt
        .iter()
        .map(|(path, _)| Path::new(path))
        .filter(|path| !reached.contains(*path))
        .map(|path| {
            format!(
                "{}: exempt, but the sidebar graph no longer reaches it",
                path.display()
            )
        })
        .collect::<Vec<_>>();
    for path in &reached {
        let text = fs::read_to_string(root.join(path))
            .with_context(|| format!("read sidebar graph file {}", path.display()))?;
        let hits = lines_outside_inline_tests(&text)
            .filter(|(_, line)| {
                SIDEBAR_GRAPH_NEEDLES
                    .iter()
                    .any(|needle| line.contains(needle))
            })
            .map(|(number, line)| format!("{}:{number}: {}", path.display(), line.trim()))
            .collect::<Vec<_>>();
        let exempted = exempt.iter().any(|(exempt, _)| Path::new(exempt) == path);
        if !exempted {
            violations.extend(hits);
        } else if hits.is_empty() {
            violations.push(format!(
                "{}: exempt, but carries no banned import; drop its exemption",
                path.display()
            ));
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!("{SIDEBAR_GRAPH_READ_ONLY}\n{}", violations.join("\n"))
}

/// The harness files the sidebar graph imports, relative to `root`: the walk
/// starts from the production files under `sidebar/` and `wakeup/` and
/// follows imports into and within `harness/` only, so a path that leaves
/// harness through another module and comes back is not followed. A `mod`
/// declaration is not an import, so a module root does not pull in every
/// child it declares.
fn sidebar_graph_harness_files(root: &Path) -> Result<BTreeSet<PathBuf>> {
    let imports = crate::atlas::file_imports(root, Path::new("crates/rimz/src"))?;
    let harness = Path::new("crates/rimz/src/harness");
    let mut queue = imports
        .keys()
        .filter(|path| {
            path.starts_with("crates/rimz/src/sidebar")
                || path.starts_with("crates/rimz/src/wakeup")
        })
        .collect::<Vec<_>>();
    let mut reached = BTreeSet::new();
    while let Some(file) = queue.pop() {
        for target in imports.get(file).into_iter().flatten() {
            if target.starts_with(harness) && reached.insert(target.clone()) {
                queue.push(target);
            }
        }
    }
    Ok(reached)
}

fn ensure_sidebar_fold_caller_state(root: &Path, files: &[PathBuf]) -> Result<()> {
    for needle in [
        concat!("Paths::", "for_workspace("),
        concat!("Paths::", "for_project_root("),
        concat!("RoomLoginSet::", "for_runtime("),
        concat!("DiagSink::", "for_workspace("),
        concat!("rimz_", "home("),
    ] {
        ensure_no_match(
            files,
            needle,
            |path| {
                !is_sidebar_enrich_source(root, path)
                    && path != root.join("crates/rimz/src/sidebar/agent_projection.rs")
            },
            "sidebar fold must not resolve ambient room paths — take the room's StatePaths from the caller",
        )?;
    }
    Ok(())
}

fn ensure_sidebar_enrich_projection_only(root: &Path, files: &[PathBuf]) -> Result<()> {
    for needle in [
        concat!("Command", "::", "new"),
        concat!("std", "::", "process"),
        "child_process",
    ] {
        ensure_no_match(
            files,
            needle,
            |path| !is_sidebar_enrich_source(root, path),
            "sidebar enrich is projection-only: subprocess lanes live in crates/rimz/src/sidebar/refresh/",
        )?;
    }
    Ok(())
}

fn ensure_no_zellij_runtime_list_panes(root: &Path, files: &[PathBuf]) -> Result<()> {
    let needle = concat!("list", "-panes");
    let mut violations = Vec::new();
    for path in files {
        if path.extension().and_then(OsStr::to_str) != Some("rs")
            || is_test_source_path(root, path)
            || !is_zellij_or_sidebar_runtime_source(root, path)
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            if line.contains(needle)
                && !is_allowed_authoritative_zellij_pane_query(root, path, line)
            {
                violations.push(format!("{}:{}: {}", path.display(), idx + 1, line.trim()));
            }
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "Zellij runtime must use presence-plugin topology; only the stale-topology confirmation path may query server panes\n{}",
        violations.join("\n")
    )
}

/// A Zellij action without `--session` exits 0 and does nothing among several
/// live sessions, so the `action` argv word is written only beside the
/// session flag: in `ZellijBackend::zellij_action`, the one builder. The
/// plugin keymap's `action` JSON field is not an argv word.
fn ensure_zellij_actions_name_the_session(root: &Path, files: &[PathBuf]) -> Result<()> {
    let needle = concat!("\"act", "ion\"");
    let session_flag = concat!("\"--sess", "ion\"");
    let mut violations = Vec::new();
    for path in files {
        if path.extension().and_then(OsStr::to_str) != Some("rs")
            || is_test_source_path(root, path)
            || !(path == &root.join("crates/rimz/src/mux/zellij.rs")
                || path.starts_with(root.join("crates/rimz/src/mux/zellij")))
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            let has_action_arg = line
                .split(needle)
                .skip(1)
                .any(|tail| !tail.trim_start().starts_with(':'));
            if has_action_arg && !line.contains(session_flag) {
                violations.push(format!("{}:{}: {}", path.display(), idx + 1, line.trim()));
            }
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "every Zellij action names its session: build it with ZellijBackend::zellij_action\n{}",
        violations.join("\n")
    )
}

fn is_allowed_authoritative_zellij_pane_query(root: &Path, path: &Path, line: &str) -> bool {
    path == root.join("crates/rimz/src/mux/zellij/backend.rs")
        && line.contains("--all")
        && line.contains("--json")
}

fn is_zellij_or_sidebar_runtime_source(root: &Path, path: &Path) -> bool {
    path == root.join("crates/rimz/src/mux/zellij.rs")
        || path.starts_with(root.join("crates/rimz/src/mux/zellij"))
        || path.starts_with(root.join("crates/rimz/src/sidebar"))
}

fn is_sidebar_enrich_source(root: &Path, path: &Path) -> bool {
    path == root.join("crates/rimz/src/sidebar/enrich.rs")
        || path.starts_with(root.join("crates/rimz/src/sidebar/enrich"))
}

fn ensure_sidebar_event_log_reads_through_rollup(root: &Path, files: &[PathBuf]) -> Result<()> {
    for needle in [
        concat!("event_log", "::", "read_all"),
        concat!("event_log", "::", "read_from_offset"),
    ] {
        ensure_no_match(
            files,
            needle,
            |path| !is_sidebar_runtime_source(root, path) || is_test_source_path(root, path),
            "sidebar event-log reads must fold through RollupCursor, not read events.log directly",
        )?;
    }
    Ok(())
}

struct DisplayKindAllowlistEntry {
    relative_path: &'static str,
    item: &'static str,
    reason: &'static str,
}

const DISPLAY_KIND_DECISION_ALLOWLIST: &[DisplayKindAllowlistEntry] = &[
    DisplayKindAllowlistEntry {
        relative_path: "crates/rimz/src/sidebar/enrich.rs",
        item: "RemoteControlServerHealth",
        reason: "remote-control server health carriers for Claude and Codex",
    },
    DisplayKindAllowlistEntry {
        relative_path: "crates/rimz/src/sidebar/enrich.rs",
        item: "claude_host_serving",
        reason: "remote-control host liveness predicate for Claude",
    },
    DisplayKindAllowlistEntry {
        relative_path: "crates/rimz/src/sidebar/enrich.rs",
        item: "RemoteControlServerHealth::probe",
        reason: "remote-control server health probe for Claude and Codex",
    },
    DisplayKindAllowlistEntry {
        relative_path: "crates/rimz/src/sidebar/enrich.rs",
        item: "RemoteControlServerHealth::for_kind",
        reason: "remote-control server health lookup by kind",
    },
    DisplayKindAllowlistEntry {
        relative_path: "crates/rimz/src/sidebar/refresh/mod.rs",
        item: "remote_control_daemon_reap_wanted",
        reason: "remote-control toggle passed into the daemon reap probe",
    },
    DisplayKindAllowlistEntry {
        relative_path: "crates/rimz/src/sidebar_pane/pets/catalog.rs",
        item: "BUILTIN_PETS",
        reason: "art: built-in pet catalog id selected by config.pet",
    },
    DisplayKindAllowlistEntry {
        relative_path: "crates/rimz/src/sidebar_pane/render/theme.rs",
        item: "Theme::clay",
        reason: "art: fixed brand clay tone for cockpit live-agent counts",
    },
];

fn ensure_no_display_agent_kind_decisions(root: &Path, files: &[PathBuf]) -> Result<()> {
    ensure_no_display_agent_kind_decisions_with(root, files, DISPLAY_KIND_DECISION_ALLOWLIST)
}

fn ensure_no_display_agent_kind_decisions_with(
    root: &Path,
    files: &[PathBuf],
    allowlist: &[DisplayKindAllowlistEntry],
) -> Result<()> {
    let kinds = derive_builtin_agent_kinds(root, files)?;
    let candidates: Vec<&PathBuf> = files
        .iter()
        .filter(|path| {
            path.extension().and_then(OsStr::to_str) == Some("rs")
                && is_sidebar_runtime_source(root, path)
                && !is_test_source_path(root, path)
        })
        .collect();

    let mut excluded_files = BTreeSet::new();
    let mut excluded_dirs = Vec::new();
    let mut parsed_files = Vec::with_capacity(candidates.len());
    for path in candidates {
        let source = fs::read_to_string(path)
            .with_context(|| format!("read display source {}", path.display()))?;
        let syntax = syn::parse_file(&source)
            .with_context(|| format!("parse display source {}", path.display()))?;
        collect_non_runtime_external_mods(
            path,
            &syntax.items,
            &mut excluded_files,
            &mut excluded_dirs,
        );
        parsed_files.push((path, syntax));
    }

    let mut matched_allowlist = vec![false; allowlist.len()];
    let mut violations = Vec::new();
    for (path, syntax) in parsed_files {
        if excluded_files.contains(path) || excluded_dirs.iter().any(|dir| path.starts_with(dir)) {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let mut visitor = DisplayKindDecisionVisitor {
            path,
            relative,
            kinds: &kinds,
            allowlist,
            matched_allowlist: &mut matched_allowlist,
            module_path: Vec::new(),
            current_impl_type: None,
            current_item: None,
            violations: &mut violations,
        };
        syn::visit::visit_file(&mut visitor, &syntax);
    }

    for (idx, entry) in allowlist.iter().enumerate() {
        if !matched_allowlist[idx] {
            violations.push(format!(
                "{}::{}: stale display kind-decision allowlist entry ({})",
                entry.relative_path, entry.item, entry.reason
            ));
        }
    }

    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "sidebar and sidebar_pane non-test code must not decide on agent kind outside the named art and remote-control allowlists\n{}",
        violations.join("\n")
    );
}

fn derive_builtin_agent_kinds(root: &Path, files: &[PathBuf]) -> Result<BTreeSet<String>> {
    let adapters_dir = root.join("crates/rimz/src/agents/adapters");
    let mut kinds = BTreeSet::new();
    for mod_file in files {
        let Ok(relative) = mod_file.strip_prefix(&adapters_dir) else {
            continue;
        };
        let components: Vec<&OsStr> = relative.iter().collect();
        let [adapter, file_name] = components.as_slice() else {
            continue;
        };
        if *file_name != OsStr::new("mod.rs") || *adapter == OsStr::new("plugin") {
            continue;
        }
        let source = fs::read_to_string(mod_file)
            .with_context(|| format!("read adapter spec {}", mod_file.display()))?;
        let syntax = syn::parse_file(&source)
            .with_context(|| format!("parse adapter spec {}", mod_file.display()))?;
        let mut file_kinds = BTreeSet::new();
        let mut collector = AgentSpecKindCollector {
            kinds: &mut file_kinds,
            saw_spec: false,
        };
        syn::visit::visit_file(&mut collector, &syntax);
        if collector.saw_spec && file_kinds.is_empty() {
            bail!(
                "adapter spec {} builds an AgentSpec whose kind is not a string literal",
                mod_file.display()
            );
        }
        kinds.append(&mut file_kinds);
    }
    if kinds.is_empty() {
        bail!(
            "derived zero built-in agent kinds from {}",
            adapters_dir.display()
        );
    }
    Ok(kinds)
}

struct AgentSpecKindCollector<'a> {
    kinds: &'a mut BTreeSet<String>,
    saw_spec: bool,
}

impl<'ast> syn::visit::Visit<'ast> for AgentSpecKindCollector<'_> {
    fn visit_expr_struct(&mut self, expr: &'ast syn::ExprStruct) {
        if expr
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "AgentSpec")
        {
            self.saw_spec = true;
            for field in &expr.fields {
                let syn::Member::Named(ident) = &field.member else {
                    continue;
                };
                if ident == "kind" {
                    if let Some(value) = string_literal_value(&field.expr) {
                        self.kinds.insert(value.to_ascii_lowercase());
                    }
                } else if ident == "aliases" {
                    let array_expr = match &field.expr {
                        syn::Expr::Reference(reference) => reference.expr.as_ref(),
                        other => other,
                    };
                    if let syn::Expr::Array(array) = array_expr {
                        for elem in &array.elems {
                            if let Some(value) = string_literal_value(elem) {
                                self.kinds.insert(value.to_ascii_lowercase());
                            }
                        }
                    }
                }
            }
        }
        syn::visit::visit_expr_struct(self, expr);
    }
}

fn string_literal_value(expr: &syn::Expr) -> Option<String> {
    let syn::Expr::Lit(lit) = expr else {
        return None;
    };
    let syn::Lit::Str(lit_str) = &lit.lit else {
        return None;
    };
    Some(lit_str.value())
}

fn collect_non_runtime_external_mods(
    parent_file: &Path,
    items: &[syn::Item],
    files: &mut BTreeSet<PathBuf>,
    dirs: &mut Vec<PathBuf>,
) {
    let Some(base_dir) = module_child_dir(parent_file) else {
        return;
    };
    for item in items {
        let syn::Item::Mod(item_mod) = item else {
            continue;
        };
        if item_mod.content.is_none() && is_cfg_test_or_testkit(&item_mod.attrs) {
            let name = item_mod.ident.to_string();
            files.insert(base_dir.join(format!("{name}.rs")));
            dirs.push(base_dir.join(name));
        }
    }
}

fn is_cfg_test_or_testkit(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let Ok(meta) = attr.parse_args::<syn::Meta>() else {
            return false;
        };
        cfg_meta_requires_test_or_testkit(&meta)
    })
}

fn cfg_meta_requires_test_or_testkit(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::NameValue(nv) if nv.path.is_ident("feature") => {
            string_literal_value(&nv.value).as_deref() == Some("testkit")
        }
        syn::Meta::List(list) if list.path.is_ident("all") => {
            let Ok(nested) = list.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            ) else {
                return false;
            };
            nested.iter().any(cfg_meta_requires_test_or_testkit)
        }
        syn::Meta::List(list) if list.path.is_ident("any") => {
            let Ok(nested) = list.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            ) else {
                return false;
            };
            !nested.is_empty() && nested.iter().all(cfg_meta_requires_test_or_testkit)
        }
        _ => false,
    }
}

struct DisplayKindDecisionVisitor<'a> {
    path: &'a Path,
    relative: String,
    kinds: &'a BTreeSet<String>,
    allowlist: &'a [DisplayKindAllowlistEntry],
    matched_allowlist: &'a mut [bool],
    module_path: Vec<String>,
    current_impl_type: Option<String>,
    current_item: Option<String>,
    violations: &'a mut Vec<String>,
}

impl DisplayKindDecisionVisitor<'_> {
    fn record_hit(&mut self, line: usize, detail: String) {
        let item_name = self.current_item.as_deref().unwrap_or("");
        let item_key = if self.module_path.is_empty() {
            item_name.to_owned()
        } else {
            format!("{}::{item_name}", self.module_path.join("::"))
        };
        if let Some(idx) = self
            .allowlist
            .iter()
            .position(|entry| entry.relative_path == self.relative && entry.item == item_key)
        {
            self.matched_allowlist[idx] = true;
            return;
        }
        self.violations
            .push(format!("{}:{line}: {detail}", self.path.display()));
    }

    fn scan_macro_tokens(&mut self, tokens: proc_macro2::TokenStream) {
        use proc_macro2::{Spacing, TokenTree};

        let items: Vec<TokenTree> = tokens.into_iter().collect();
        let mut idx = 0;
        while idx < items.len() {
            match &items[idx] {
                TokenTree::Group(group) => {
                    self.scan_macro_tokens(group.stream());
                    idx += 1;
                }
                TokenTree::Ident(ident) => {
                    let is_std_root = ident == "std" || ident == "core";
                    if is_std_root && idx + 2 < items.len() {
                        let is_colons = matches!(
                            (&items[idx + 1], &items[idx + 2]),
                            (TokenTree::Punct(a), TokenTree::Punct(b))
                                if a.as_char() == ':'
                                    && a.spacing() == Spacing::Joint
                                    && b.as_char() == ':'
                        );
                        if is_colons {
                            idx += 1;
                            while idx + 2 < items.len() {
                                let next_colons = matches!(
                                    (&items[idx], &items[idx + 1]),
                                    (TokenTree::Punct(a), TokenTree::Punct(b))
                                        if a.as_char() == ':'
                                            && a.spacing() == Spacing::Joint
                                            && b.as_char() == ':'
                                );
                                if next_colons && matches!(items[idx + 2], TokenTree::Ident(_)) {
                                    idx += 3;
                                } else {
                                    break;
                                }
                            }
                            continue;
                        }
                    }
                    syn::visit::Visit::visit_ident(self, ident);
                    idx += 1;
                }
                TokenTree::Literal(lit) => {
                    let tokens: proc_macro2::TokenStream = TokenTree::Literal(lit.clone()).into();
                    if let Ok(lit_str) = syn::parse2::<syn::LitStr>(tokens.clone()) {
                        syn::visit::Visit::visit_lit_str(self, &lit_str);
                    } else if let Ok(lit_byte_str) = syn::parse2::<syn::LitByteStr>(tokens.clone())
                    {
                        syn::visit::Visit::visit_lit_byte_str(self, &lit_byte_str);
                    } else if let Ok(lit_cstr) = syn::parse2::<syn::LitCStr>(tokens) {
                        syn::visit::Visit::visit_lit_cstr(self, &lit_cstr);
                    }
                    idx += 1;
                }
                _ => idx += 1,
            }
        }
    }

    fn check_literal(&mut self, line: usize, value: &str) {
        if self.kinds.contains(&value.to_ascii_lowercase()) {
            self.record_hit(line, format!("kind literal \"{value}\""));
        }
    }
}

impl<'ast> syn::visit::Visit<'ast> for DisplayKindDecisionVisitor<'_> {
    fn visit_attribute(&mut self, _attr: &'ast syn::Attribute) {}

    fn visit_item(&mut self, item: &'ast syn::Item) {
        if is_cfg_test_or_testkit(item_attrs(item)) {
            return;
        }
        let prev_item = self.current_item.clone();
        let prev_impl = self.current_impl_type.clone();
        match item {
            syn::Item::Fn(item_fn) => self.current_item = Some(item_fn.sig.ident.to_string()),
            syn::Item::Struct(item_struct) => {
                self.current_item = Some(item_struct.ident.to_string())
            }
            syn::Item::Enum(item_enum) => self.current_item = Some(item_enum.ident.to_string()),
            syn::Item::Const(item_const) => self.current_item = Some(item_const.ident.to_string()),
            syn::Item::Static(item_static) => {
                self.current_item = Some(item_static.ident.to_string())
            }
            syn::Item::Type(item_type) => self.current_item = Some(item_type.ident.to_string()),
            syn::Item::Trait(item_trait) => self.current_item = Some(item_trait.ident.to_string()),
            syn::Item::Impl(item_impl) => {
                self.current_impl_type = impl_self_type_name(&item_impl.self_ty);
            }
            syn::Item::Mod(item_mod) => {
                self.module_path.push(item_mod.ident.unraw().to_string());
                self.current_item = None;
                self.current_impl_type = None;
            }
            _ => {}
        }
        syn::visit::visit_item(self, item);
        if matches!(item, syn::Item::Mod(_)) {
            self.module_path.pop();
        }
        self.current_item = prev_item;
        self.current_impl_type = prev_impl;
    }

    fn visit_item_use(&mut self, item_use: &'ast syn::ItemUse) {
        if let syn::UseTree::Path(root_path) = &item_use.tree
            && (root_path.ident == "std" || root_path.ident == "core")
        {
            return;
        }
        syn::visit::visit_item_use(self, item_use);
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        if is_cfg_test_or_testkit(impl_item_attrs(item)) {
            return;
        }
        let prev_item = self.current_item.clone();
        let member = match item {
            syn::ImplItem::Fn(method) => Some(method.sig.ident.to_string()),
            syn::ImplItem::Const(assoc_const) => Some(assoc_const.ident.to_string()),
            syn::ImplItem::Type(assoc_type) => Some(assoc_type.ident.to_string()),
            _ => None,
        };
        if let Some(member) = member {
            self.current_item = Some(match &self.current_impl_type {
                Some(ty) => format!("{ty}::{member}"),
                None => member,
            });
        }
        syn::visit::visit_impl_item(self, item);
        self.current_item = prev_item;
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        if is_cfg_test_or_testkit(&field.attrs) {
            return;
        }
        syn::visit::visit_field(self, field);
    }

    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        if is_cfg_test_or_testkit(stmt_attrs(stmt)) {
            return;
        }
        syn::visit::visit_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        if is_cfg_test_or_testkit(expr_attrs(expr)) {
            return;
        }
        syn::visit::visit_expr(self, expr);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path
            .segments
            .first()
            .is_some_and(|seg| seg.ident == "std" || seg.ident == "core")
        {
            for segment in &path.segments {
                syn::visit::visit_path_arguments(self, &segment.arguments);
            }
            return;
        }
        syn::visit::visit_path(self, path);
    }

    fn visit_lit_str(&mut self, lit: &'ast syn::LitStr) {
        self.check_literal(lit.span().start().line, &lit.value());
    }

    fn visit_lit_byte_str(&mut self, lit: &'ast syn::LitByteStr) {
        self.check_literal(
            lit.span().start().line,
            &String::from_utf8_lossy(&lit.value()),
        );
    }

    fn visit_lit_cstr(&mut self, lit: &'ast syn::LitCStr) {
        self.check_literal(lit.span().start().line, &lit.value().to_string_lossy());
    }

    fn visit_ident(&mut self, ident: &'ast syn::Ident) {
        let name = ident.unraw().to_string();
        if name == concat!("home_", "series") {
            self.record_hit(
                ident.span().start().line,
                format!("direct {} lookup", concat!("home_", "series")),
            );
            return;
        }
        if let Some(matched) = ident_matches_kind(&name, self.kinds) {
            self.record_hit(
                ident.span().start().line,
                format!("provider-named identifier `{name}` (matches `{matched}`)"),
            );
        }
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.visit_path(&mac.path);
        self.scan_macro_tokens(mac.tokens.clone());
    }
}

fn impl_self_type_name(ty: &syn::Type) -> Option<String> {
    let syn::Type::Path(type_path) = ty else {
        return None;
    };
    type_path
        .path
        .segments
        .last()
        .map(|segment| segment.ident.to_string())
}

fn ident_matches_kind<'a>(ident: &str, kinds: &'a BTreeSet<String>) -> Option<&'a str> {
    let lower = ident.to_ascii_lowercase();
    if let Some(found) = kinds.get(&lower) {
        return Some(found.as_str());
    }
    let words = split_ident_words(ident);
    for word in &words {
        if let Some(found) = kinds.get(word) {
            return Some(found.as_str());
        }
    }
    for pair in words.windows(2) {
        let joined = format!("{}{}", pair[0], pair[1]);
        if let Some(found) = kinds.get(&joined) {
            return Some(found.as_str());
        }
    }
    None
}

fn split_ident_words(ident: &str) -> Vec<String> {
    let mut words = Vec::new();
    for segment in ident.split('_') {
        if segment.is_empty() {
            continue;
        }
        let chars: Vec<char> = segment.chars().collect();
        let mut start = 0;
        for idx in 1..chars.len() {
            let prev = chars[idx - 1];
            let curr = chars[idx];
            let next = chars.get(idx + 1).copied();
            let boundary = (curr.is_ascii_uppercase() && !prev.is_ascii_uppercase())
                || (curr.is_ascii_uppercase()
                    && prev.is_ascii_uppercase()
                    && next.is_some_and(|ch| ch.is_ascii_lowercase()));
            if boundary {
                words.push(
                    chars[start..idx]
                        .iter()
                        .collect::<String>()
                        .to_ascii_lowercase(),
                );
                start = idx;
            }
        }
        words.push(
            chars[start..]
                .iter()
                .collect::<String>()
                .to_ascii_lowercase(),
        );
    }
    words
}

fn is_sidebar_runtime_source(root: &Path, path: &Path) -> bool {
    path.starts_with(root.join("crates/rimz/src/sidebar"))
        || path.starts_with(root.join("crates/rimz/src/sidebar_pane"))
}

fn is_test_source_path(root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    relative
        .components()
        .any(|component| component.as_os_str() == OsStr::new("tests"))
        || relative
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(|name| name == "tests.rs" || name.ends_with("_tests.rs"))
}

fn ensure_store_durability(root: &Path, files: &[PathBuf]) -> Result<()> {
    for needle in [concat!(".sync_", "all("), concat!(".sync_", "data(")] {
        ensure_no_match(
            files,
            needle,
            |path| path.ends_with("crates/rimz/src/disk/atomic.rs") || is_docs_or_xtask(root, path),
            "fsync syscalls live in disk/atomic.rs alone — route through its helpers",
        )?;
    }
    Ok(())
}

fn ensure_participant_identity(root: &Path, files: &[PathBuf]) -> Result<()> {
    const CLI_PINS: &[&str] = &[
        "crates/rimz/src/cli/hooks.rs",
        "crates/rimz/src/cli/pane.rs",
        "crates/rimz/src/cli/sidebar.rs",
        "crates/rimz/src/cli/statusline.rs",
        "crates/rimz/src/cli/supervised/pane.rs",
    ];
    const HOOK_DRAIN_PINS: &[&str] = &[
        "crates/rimz/src/hook_drain.rs",
        "crates/rimz/src/hook_drain",
    ];
    let cli_root = root.join("crates/rimz/src/cli");
    let hook_drain: Vec<PathBuf> = HOOK_DRAIN_PINS
        .iter()
        .map(|relative| root.join(relative))
        .collect();
    let in_scope = |path: &Path| {
        if is_test_source_path(root, path) || path.extension().and_then(OsStr::to_str) != Some("rs")
        {
            return false;
        }
        let participant_cli = path.starts_with(&cli_root)
            && matches!(
                path.file_name().and_then(OsStr::to_str),
                Some("hooks.rs" | "statusline.rs" | "pane.rs" | "sidebar.rs")
            );
        participant_cli || hook_drain.iter().any(|pin| path.starts_with(pin))
    };
    let pins: Vec<&str> = CLI_PINS.iter().chain(HOOK_DRAIN_PINS).copied().collect();
    ensure_pinned_paths_exist(root, files, "ensure_participant_identity", &pins, in_scope)?;
    ensure_no_match(
        files,
        concat!("WorkspaceResolver::", "resolve("),
        |path| !in_scope(path),
        "participant surfaces resolve identity through the session pin — use resolve_participant",
    )
}

/// Rejects an invariant check whose pinned file or directory prefix disappeared
/// or stopped matching any scanned non-test `.rs` file, so a file move fails
/// loud instead of silently passing a no-op scan.
fn ensure_pinned_paths_exist(
    root: &Path,
    files: &[PathBuf],
    check: &str,
    pins: &[&str],
    scanned: impl Fn(&Path) -> bool,
) -> Result<()> {
    let missing: Vec<&str> = pins
        .iter()
        .copied()
        .filter(|relative| {
            let full = root.join(relative);
            !full.exists()
                || !files.iter().any(|path| {
                    path.starts_with(&full)
                        && path.extension().and_then(OsStr::to_str) == Some("rs")
                        && !is_test_source_path(root, path)
                        && scanned(path)
                })
        })
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    bail!(
        "{check}: pinned invariant path is missing or untracked: {}",
        missing.join(", ")
    );
}

fn ensure_room_creators(root: &Path, files: &[PathBuf]) -> Result<()> {
    let src = root.join("crates/rimz/src");
    let creators = [
        "cli/mod.rs",
        "cli/room",
        "cli/workspace.rs",
        "launcher/checkout.rs",
        "room/birth.rs",
        "room/mod.rs",
        "harness/rebirth.rs",
        "store/mod.rs",
    ]
    .map(|path| src.join(path));
    let mut violations = Vec::new();
    for path in files {
        if !path.starts_with(&src)
            || path.extension().and_then(OsStr::to_str) != Some("rs")
            || is_test_source_path(root, path)
            || path == &src.join("testkit.rs")
            || path.starts_with(src.join("testkit"))
            || creators.iter().any(|creator| path.starts_with(creator))
        {
            continue;
        }
        let source = fs::read_to_string(path)?;
        let tests = inline_tests_lines(&source);
        for (idx, line) in source.lines().enumerate() {
            if tests
                .as_ref()
                .is_some_and(|tests| tests.contains(&(idx + 1)))
            {
                continue;
            }
            if !line.trim_start().starts_with("//")
                && [concat!("open_", "store("), concat!("Store::", "open(")]
                    .iter()
                    .any(|needle| line.contains(needle))
            {
                violations.push(format!("{}:{}: {}", path.display(), idx + 1, line.trim()));
            }
        }
    }
    if !violations.is_empty() {
        bail!(
            "only room-choosing commands create stores; participants use the existing door\n{}",
            violations.join("\n")
        );
    }
    Ok(())
}

fn ensure_integration_fixture_home(root: &Path, files: &[PathBuf]) -> Result<()> {
    let tests_root = root.join("crates/rimz/tests");
    for needle in [
        concat!("WorkspaceResolver::", "resolve("),
        concat!("Paths::", "for_project_root("),
        concat!("Paths::", "for_workspace("),
        concat!("persisted_", "project_root("),
        concat!("resolve_", "participant"),
    ] {
        ensure_no_match(
            files,
            needle,
            |path| {
                !path.starts_with(&tests_root)
                    || (needle == concat!("Paths::", "for_workspace(")
                        // Fixture binaries inherit their caller's pinned home.
                        && path.starts_with(tests_root.join("fixtures")))
            },
            "integration identity must use the fixture home because the child runs under the fixture's RIMZ_HOME — use common::Env::resolve_workspace, or pass the fixture home to resolve_under / StatePaths::for_project_root_under",
        )?;
    }
    Ok(())
}

fn ensure_rimz_block_registry(root: &Path, files: &[PathBuf]) -> Result<()> {
    use syn::visit::Visit;

    #[derive(Default)]
    struct Tags(Vec<String>);
    impl<'ast> Visit<'ast> for Tags {
        fn visit_expr_lit(&mut self, literal: &'ast syn::ExprLit) {
            if let syn::Lit::Str(tag) = &literal.lit {
                self.0.push(tag.value());
            }
        }
    }

    #[derive(Default)]
    struct Named(Vec<String>);
    impl<'ast> Visit<'ast> for Named {
        fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
            if let Some(segment) = path.path.segments.last() {
                self.0.push(segment.ident.to_string());
            }
        }
    }

    let registry = root.join("crates/rimz/src/agents/payload.rs");
    let source = fs::read_to_string(&registry)?;
    let parsed = syn::parse_file(&source)?;
    let mut tags = Tags::default();
    let mut registered = Named::default();
    let mut variants = Vec::new();
    for item in &parsed.items {
        match item {
            syn::Item::Enum(item) if item.ident == "RimzBlock" => {
                variants.extend(
                    item.variants
                        .iter()
                        .map(|variant| variant.ident.to_string()),
                );
            }
            syn::Item::Impl(item) if matches!(item.self_ty.as_ref(), syn::Type::Path(ty) if ty.path.is_ident("RimzBlock")) => {
                for member in &item.items {
                    match member {
                        syn::ImplItem::Fn(method) if method.sig.ident == "tag" => {
                            tags.visit_block(&method.block);
                        }
                        syn::ImplItem::Const(item) if item.ident == "ALL" => {
                            registered.visit_expr(&item.expr);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if tags.0.is_empty() || variants.is_empty() {
        bail!("RimzBlock must declare its variants and their wrapper tag literals");
    }
    // `tag` is a wildcard-free match, so a new variant breaks the build there.
    // Nothing forces it into `ALL`, which is the set `peel_rimz_blocks` walks:
    // a wrapper missing from it composes fine and is never peeled back out,
    // which is RimZ-authored text left sitting inside a user prompt.
    let unregistered = variants
        .iter()
        .filter(|variant| !registered.0.contains(variant))
        .cloned()
        .collect::<Vec<_>>();
    if !unregistered.is_empty() {
        bail!(
            "RimzBlock::ALL must list every variant or peel_rimz_blocks skips it: {}",
            unregistered.join(", ")
        );
    }
    let mut violations = Vec::new();
    for path in files {
        if path == &registry
            || is_test_source_path(root, path)
            || path.extension().and_then(OsStr::to_str) != Some("rs")
            || !(path.starts_with(root.join("crates/rimz/src"))
                || path.starts_with(root.join("xtask/src")))
        {
            continue;
        }
        let source = fs::read_to_string(path)?;
        // A fixture asserting the composed wire text is a guard, not a risk.
        let tests = inline_tests_lines(&source);
        for (idx, line) in source.lines().enumerate() {
            if tests
                .as_ref()
                .is_some_and(|tests| tests.contains(&(idx + 1)))
            {
                continue;
            }
            if tags.0.iter().any(|tag| line.contains(tag)) {
                violations.push(format!("{}:{}: {}", path.display(), idx + 1, line.trim()));
            }
        }
    }
    if !violations.is_empty() {
        bail!(
            "RimZ wrapper tags live in agents/payload.rs — compose through wrap_rimz_block\n{}",
            violations.join("\n")
        );
    }
    Ok(())
}

fn ensure_no_match(
    files: &[PathBuf],
    needle: &str,
    allow: impl Fn(&Path) -> bool,
    message: &str,
) -> Result<()> {
    let mut violations = Vec::new();
    for path in files {
        if allow(path) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            if line.contains(needle) {
                violations.push(format!("{}:{}: {}", path.display(), idx + 1, line.trim()));
            }
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!("{message}\n{}", violations.join("\n"));
}

/// Only reporting code reads the embedded built-in support report or its
/// summary accessor, or names a support-level type (`cli/coverage.rs`, the
/// summary module itself, and the test-only report builder, plus the module
/// declarations and `pub use` re-export in `agents/mod.rs`). Production runtime
/// code reads typed facts on `Capabilities` / `AgentDefinition` instead.
fn ensure_support_report_confined_to_reporting(root: &Path, files: &[PathBuf]) -> Result<()> {
    let source_root = root.join("crates/rimz/src");
    let support_levels_file = root.join("crates/rimz/src/agents/support_levels.rs");
    let support_report_dir = root.join("crates/rimz/src/agents/support_report");
    let coverage_cli = root.join("crates/rimz/src/cli/coverage.rs");
    let agents_mod = root.join("crates/rimz/src/agents/mod.rs");
    let needles = [
        concat!("support_", "levels"),
        concat!("support_", "grids"),
        concat!("support_", "report"),
        "AdapterSupport",
        "AreaProgress",
        "GridCell",
        "GridCellState",
        "GridRow",
        "MissingElement",
        "MissingOutcome",
        "ProgressByArea",
        "SupportGrids",
        "SupportLevel",
    ];
    let mod_support_levels = concat!("mod support_", "levels;");
    let mod_support_report = concat!("mod support_", "report;");
    let pub_use_prefix = concat!("pub use support_", "levels::");
    let mut violations = Vec::new();
    for path in files {
        if path.extension().and_then(OsStr::to_str) != Some("rs")
            || !path.starts_with(&source_root)
            || path == &support_levels_file
            || path.starts_with(&support_report_dir)
            || path == &coverage_cli
            || is_test_source_path(root, path)
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let inline_tests = inline_tests_lines(&text);
        let stripped = code_without_comments(&text);
        let is_agents_mod = path == &agents_mod;
        let mut in_reexport = false;
        for (idx, line) in stripped.lines().enumerate() {
            let line_number = idx + 1;
            if inline_tests
                .as_ref()
                .is_some_and(|range| range.contains(&line_number))
            {
                continue;
            }
            let trimmed = line.trim();
            if is_agents_mod {
                if in_reexport {
                    let allowed_tail = !trimmed.contains('(')
                        && trimmed.find(';').is_none_or(|pos| pos + 1 == trimmed.len());
                    if trimmed.ends_with(';') {
                        in_reexport = false;
                    }
                    if allowed_tail {
                        continue;
                    }
                } else if trimmed == mod_support_levels || trimmed == mod_support_report {
                    continue;
                } else if trimmed.starts_with(pub_use_prefix)
                    && !trimmed.contains('(')
                    && trimmed.find(';').is_none_or(|pos| pos + 1 == trimmed.len())
                {
                    if !trimmed.ends_with(';') {
                        in_reexport = true;
                    }
                    continue;
                }
            }
            if needles.iter().any(|needle| line.contains(needle)) {
                violations.push(format!("{}:{}: {}", path.display(), line_number, trimmed));
            }
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "built-in support levels and the embedded support report stay confined to reporting code \
         (see crates/rimz/src/agents/AGENTS.md); production runtime decisions must read typed \
         Capabilities facts instead\n{}",
        violations.join("\n")
    );
}

/// Only the host's mint grants a sidebar image permit, so every pixel slot take and
/// kitty graphics write traces back to the host's on-screen reading or jump landing.
/// The permit's own file and test or testkit sources are exempt. The compiler already
/// keeps the tuple constructor inside that file; it is rejected here too, for the day
/// the file gains a second item or a child module.
fn ensure_image_permit_minted_only_by_host(root: &Path, files: &[PathBuf]) -> Result<()> {
    let source_root = root.join("crates/rimz/src");
    let admitted = [
        "crates/rimz/src/sidebar_pane/app/image_permit.rs",
        "crates/rimz/src/sidebar_pane/pixel/permit.rs",
    ]
    .map(|path| root.join(path));
    let exempt = |path: &Path| {
        !path.starts_with(&source_root)
            || admitted.iter().any(|admitted| admitted == path)
            || path.starts_with(source_root.join("testkit"))
            || is_test_source_path(root, path)
    };
    for constructor in [concat!("grant_by", "_host"), concat!("ImagePermit", "(")] {
        ensure_no_match(
            files,
            constructor,
            exempt,
            "only the sidebar host's mint grants an image permit: take the permit the paint pass minted",
        )?;
    }
    Ok(())
}

fn ensure_sidebar_render_runtime_uses_snapshot_clock(root: &Path, files: &[PathBuf]) -> Result<()> {
    let render_root = root.join("crates/rimz/src/sidebar_pane/render");
    let mut violations = Vec::new();
    for path in files {
        if !path.starts_with(&render_root)
            || path.extension().and_then(OsStr::to_str) != Some("rs")
            || path
                .strip_prefix(&render_root)
                .ok()
                .is_some_and(path_has_tests_component)
            || path
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name == "tests.rs" || name.ends_with("_tests.rs"))
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for (line_number, line) in lines_outside_inline_tests(&text) {
            if line.contains(concat!("Timestamp", "::", "now()")) {
                violations.push(format!(
                    "{}:{}: {}",
                    path.display(),
                    line_number,
                    line.trim()
                ));
            }
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "sidebar render runtime must use the snapshot clock; pass snapshot.now/current frame time instead of Timestamp::now()\n{}",
        violations.join("\n")
    );
}

fn ensure_sidebar_loop_runtime_uses_driver_clock(root: &Path, files: &[PathBuf]) -> Result<()> {
    let app_root = root.join("crates/rimz/src/sidebar_pane/app");
    let mut violations = Vec::new();
    for path in files {
        let shared_view_runtime = path == &app_root.join("loop_state/shared.rs");
        if !shared_view_runtime
            && (path.parent() != Some(app_root.as_path())
                || !matches!(
                    path.file_name().and_then(OsStr::to_str),
                    Some(
                        "loop_state.rs"
                            | "view_state.rs"
                            | "views.rs"
                            | "health.rs"
                            | "remind.rs"
                            | "timing.rs"
                    )
                ))
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for (line_number, line) in lines_outside_inline_tests(&text) {
            let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
            if [
                "Instant::now",
                "Timestamp::now",
                "SystemTime::now",
                "unix_now_ms",
                ".elapsed(",
            ]
            .iter()
            .any(|needle| compact.contains(needle))
            {
                violations.push(format!(
                    "{}:{}: {}",
                    path.display(),
                    line_number,
                    line.trim()
                ));
            }
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "sidebar loop runtime must use the driver clock; pass loop time instead of sampling a wall clock\n{}",
        violations.join("\n")
    );
}

fn path_has_tests_component(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == OsStr::new("tests"))
}

/// Sidebar and palette render code name color intent through a component token or a
/// semantic accessor, never a raw terminal color — so the four-layer theme
/// stays the one place hue is decided. The only `Color::` path render code may
/// write is the `Color::Reset` sentinel: the 16 named ANSI variants are intent,
/// and `Color::Indexed`/`Color::Rgb` constructors are already-resolved emit
/// values the theme pipeline mints, never hand-picked in render. The render-side
/// theme module (which resolves `Tone` into ratatui carriers) is exempt, as are
/// test modules — tests legitimately assert carrier→slot mappings. See
/// docs/internals/theme.md and docs/contributing/rust-conventions.md.
fn ensure_no_hardcoded_ui_colors(root: &Path, files: &[PathBuf]) -> Result<()> {
    let render_roots = [
        root.join("crates/rimz/src/sidebar_pane/render"),
        root.join("crates/rimz/src/cli/palette"),
    ];
    let mut violations = Vec::new();
    for path in files {
        if path.extension().and_then(OsStr::to_str) != Some("rs") {
            continue;
        }
        let Some(relative) = render_roots
            .iter()
            .find_map(|root| path.strip_prefix(root).ok())
        else {
            continue;
        };
        if ui_color_exempt(relative) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for (line_number, line) in ui_color_violation_lines(&text) {
            violations.push(format!(
                "{}:{}: {}",
                path.display(),
                line_number,
                line.trim()
            ));
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "sidebar and palette render must name color through a component token \
         (theme.component(Component::…)) \
         or a semantic accessor (theme.good/warn/caution/alarm, body/muted/faint/rule), never a \
         Color variant; only Color::Reset may be named — Color::Indexed/Rgb are minted by the \
         theme pipeline, not hand-picked in render — see docs/internals/theme.md\n{}",
        violations.join("\n")
    );
}

/// Render files that connect the color pipeline to the screen: the render-side
/// theme module and its component tokens, which turn a `Tone` into a ratatui
/// carrier. Test modules are exempt too. Scheme parsing, OKLab math, and the
/// shared ANSI serializer live outside this scan entirely.
fn ui_color_exempt(relative: &Path) -> bool {
    let file = relative.file_name().and_then(OsStr::to_str);
    file == Some("theme.rs")
        || relative
            .components()
            .any(|component| component.as_os_str() == OsStr::new("theme"))
        || path_has_tests_component(relative)
        || file.is_some_and(|name| name == "tests.rs" || name.ends_with("_tests.rs"))
}

/// The banned `Color::` carrier lines outside any inline `mod tests` block. The
/// only `Color::` path render code may write is the `Color::Reset` sentinel: the
/// 16 named ANSI variants are intent, and `Color::Indexed`/`Color::Rgb`
/// constructors are already-resolved emit values that only the theme pipeline
/// mints. Needles are `concat!`-split so this file never trips its own grep.
fn ui_color_violation_lines(text: &str) -> Vec<(usize, &str)> {
    const BANNED: [&str; 18] = [
        concat!("Color", "::", "Red"),
        concat!("Color", "::", "Green"),
        concat!("Color", "::", "Yellow"),
        concat!("Color", "::", "Blue"),
        concat!("Color", "::", "Magenta"),
        concat!("Color", "::", "Cyan"),
        concat!("Color", "::", "Gray"),
        concat!("Color", "::", "DarkGray"),
        concat!("Color", "::", "LightRed"),
        concat!("Color", "::", "LightGreen"),
        concat!("Color", "::", "LightYellow"),
        concat!("Color", "::", "LightBlue"),
        concat!("Color", "::", "LightMagenta"),
        concat!("Color", "::", "LightCyan"),
        concat!("Color", "::", "White"),
        concat!("Color", "::", "Black"),
        concat!("Color", "::", "Indexed"),
        concat!("Color", "::", "Rgb"),
    ];
    lines_outside_inline_tests(text)
        .filter(|(_, line)| {
            BANNED
                .iter()
                .any(|needle| names_color_variant(line, needle))
        })
        .collect()
}

fn ensure_cli_color_provenance(root: &Path, files: &[PathBuf]) -> Result<()> {
    let cli_root = root.join("crates/rimz/src/cli");
    let palette = cli_root.join("render/palette.rs");
    let mut violations = Vec::new();
    for path in files {
        if path.extension().and_then(OsStr::to_str) != Some("rs")
            || !path.starts_with(&cli_root)
            || path == &palette
            || is_test_source_path(root, path)
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        for (idx, line) in cli_color_violation_lines(&text) {
            violations.push(format!("{}:{}: {}", path.display(), idx, line.trim()));
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "CLI colors resolve through cli::render::palette accessors; construct no anstyle colors elsewhere\n{}",
        violations.join("\n")
    )
}

fn cli_color_violation_lines(text: &str) -> Vec<(usize, &str)> {
    const BANNED: [&str; 4] = [
        concat!("anstyle", "::", "Color"),
        concat!("Rgb", "Color("),
        concat!("Ansi256", "Color("),
        concat!("AnsiColor", "::"),
    ];
    lines_outside_inline_tests(text)
        .filter(|(_, line)| BANNED.iter().any(|needle| line.contains(needle)))
        .collect()
}

fn ensure_brand_resolution_single_home(root: &Path, files: &[PathBuf]) -> Result<()> {
    let definition = root.join("crates/rimz/src/agents/definition.rs");
    let provider = root.join("crates/rimz/src/theme/provider.rs");
    let plugin_definition = root.join("crates/rimz/src/agents/adapters/plugin/mod.rs");
    let needle = concat!(".brand", ".color");
    let mut violations = Vec::new();
    for path in files {
        if path.extension().and_then(OsStr::to_str) != Some("rs")
            || path == &definition
            || path == &provider
            || path == &plugin_definition
            || is_test_source_path(root, path)
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        for (idx, line) in lines_outside_inline_tests(&text) {
            if line.contains(needle) {
                violations.push(format!("{}:{}: {}", path.display(), idx, line.trim()));
            }
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "provider brand identity resolves through theme::resolve_provider_identity\n{}",
        violations.join("\n")
    )
}

fn lines_outside_inline_tests(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut in_tests = false;
    text.lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line))
        .filter(move |(_, line)| {
            // `mod tests;` mounts a sibling file; only an inline body starts the region.
            // A trailing `//` comment is dropped first, so `mod tests; // note` stays a mount.
            let code = line.split_once("//").map_or(*line, |(code, _)| code);
            if code.trim_start().starts_with("mod tests") && !code.trim_end().ends_with(';') {
                in_tests = true;
            }
            !in_tests
        })
}

/// True when `line` writes `needle` (a `Color::<Variant>` path) as its own
/// identifier, not as the tail of a longer one like `ThemeColor::Indexed`.
fn names_color_variant(line: &str, needle: &str) -> bool {
    let mut from = 0;
    while let Some(rel) = line[from..].find(needle) {
        let at = from + rel;
        let glued_to_prefix = line[..at]
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_alphanumeric() || ch == '_');
        if !glued_to_prefix {
            return true;
        }
        from = at + needle.len();
    }
    false
}

fn ensure_no_hardcoded_glyphs(root: &Path, files: &[PathBuf]) -> Result<()> {
    let render_root = root.join("crates/rimz/src/sidebar_pane/render");
    let mut violations = Vec::new();
    for path in files {
        if path.extension().and_then(OsStr::to_str) != Some("rs") || !path.starts_with(&render_root)
        {
            continue;
        }
        let Ok(relative) = path.strip_prefix(&render_root) else {
            continue;
        };
        if ui_glyph_exempt(relative) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for (line_number, line) in ui_glyph_violation_lines(&text) {
            violations.push(format!(
                "{}:{}: {}",
                path.display(),
                line_number,
                line.trim()
            ));
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "sidebar render glyphs must route through theme.glyph(GlyphRole::…); the shipped catalog \
         lives in crates/rimz/src/theme/glyphs.rs and animation defaults live in \
         render/animation.rs\n{}",
        violations.join("\n")
    );
}

/// Render files allowed to write glyph literals: the animation module, which
/// owns the spinner frame sequences, plus every test module — tests legitimately
/// assert rendered shapes. The shipped catalog lives in the shared theme core
/// (`crates/rimz/src/theme/glyphs.rs`), outside this scan entirely.
fn ui_glyph_exempt(relative: &Path) -> bool {
    let file = relative.file_name().and_then(OsStr::to_str);
    file == Some("animation.rs")
        || path_has_tests_component(relative)
        || file.is_some_and(|name| name == "tests.rs" || name.ends_with("_tests.rs"))
}

fn ui_glyph_violation_lines(text: &str) -> Vec<(usize, &str)> {
    const BANNED: [&str; 64] = [
        "◇", "↘", "↗", "◌", "◍", "◎", "↻", "⧉", "¤", "⇅", "∞", "━", "─", "╸", "╺", "▰", "▱", "▐",
        "▕", "▣", "▢", "▤", "◔", "◑", "◕", "◉", "▌", "▎", "🮇", "┤", "├", "⑂", "⇡", "⇣", "≡", "✓",
        "┄", "⌘", "⚠", "⇄", "●", "○", "⋯", "↕", "⏎", "␣", "✉", "↔", "⟳", "✕", "╭", "╮", "╰", "╯",
        "│", "╱", "╎", "·", "▸", "▾", "▏", "▬", "⌃", "❄",
    ];
    lines_outside_inline_tests(text)
        .filter(|(_, line)| {
            !line.trim_start().starts_with("//")
                && BANNED.iter().any(|needle| line.contains(needle))
        })
        .collect()
}

fn ensure_sidebar_enrich_folds_before_live_panes(root: &Path) -> Result<()> {
    let path = root.join("crates/rimz/src/sidebar/enrich.rs");
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let Some(live_fold) = text
        .find("with_live_panes_and_diagnostics(")
        .or_else(|| text.find("with_live_panes("))
    else {
        bail!("sidebar enrich spine must fold a live pane frame through with_live_panes");
    };
    let after_live = &text[live_fold..];
    let mut violations = Vec::new();
    for needle in [
        ".with_project_root(",
        ".with_worktree_roots(",
        ".with_root_class(",
        ".with_agent_context(",
        ".with_subagent_context(",
        ".with_agent_activity(",
        ".drop_dead_daemon_sessions(",
        ".reap_stale_sessions(",
    ] {
        if let Some(offset) = after_live.find(needle) {
            let line = text[..live_fold + offset]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count()
                + 1;
            violations.push(format!("{}:{}: {}", path.display(), line, needle));
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "sidebar enrich rollup/context/liveness folds must stay before with_live_panes\n{}",
        violations.join("\n")
    );
}

fn ensure_card_admission_predicate(root: &Path) -> Result<()> {
    let path = root.join("crates/rimz/src/store/snapshot/view/live.rs");
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let Some(live_fold) = text.find("pub fn with_live_panes(") else {
        bail!("sidebar live-pane fold must stay in view/live.rs");
    };
    let after = &text[live_fold..];
    let Some(groups_fold) = after.find("self.worktree_groups =") else {
        bail!("with_live_panes_and_diagnostics must build worktree groups after card admission");
    };
    let body = &after[..groups_fold];
    let Some(fold_start) = body.find("fn with_live_panes_and_diagnostics(") else {
        bail!(
            "with_live_panes_and_diagnostics must stay before worktree group assembly in view/live.rs"
        );
    };
    let fold_body = &body[fold_start..];
    if !fold_body.contains("pane_admits_card(pane, exclude, &bindings)") {
        bail!("with_live_panes_and_diagnostics must filter rows through pane_admits_card");
    }
    let mut violations = Vec::new();
    for needle in [
        "command_is_sidebar_chrome",
        "pane_is_host",
        "pane.pane_id !=",
        "pane.pane_id ==",
    ] {
        if let Some(offset) = body.find(needle) {
            let line = text[..live_fold + offset]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count()
                + 1;
            violations.push(format!("{}:{}: {}", path.display(), line, needle));
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "with_live_panes_and_diagnostics card-admission filtering must stay behind pane_admits_card\n{}",
        violations.join("\n")
    );
}

fn ensure_config_template_sections(root: &Path) -> Result<()> {
    let required = [
        (
            root.join("crates/rimz/src/config/templates/config.template.toml"),
            &[
                "[remote_control]",
                "[accounts]",
                "[accounts.usage_limit_usd]",
                "[notifications]",
                "[sidebar]",
                "[mux]",
                "[zellij]",
                "[tmux]",
                "[resume]",
            ][..],
        ),
        (
            root.join("crates/rimz/src/config/templates/theme.template.toml"),
            &[
                "[theme]",
                "[theme.display]",
                "[theme.display.context_meter]",
                "[theme.display.budget_bar]",
                "[theme.display.budget_bar.burn_rate]",
                "[theme.display.highlight_steps]",
                "[theme.display.popup]",
                "[theme.pets]",
                "[theme.animations]",
                "[theme.glyphs]",
                "[theme.glyphs.unicode.status]",
                "[theme.glyphs.nerd_font.status]",
                "[theme.providers]",
                "[colors.primary]",
            ][..],
        ),
        (
            root.join("crates/rimz/src/config/templates/config.template.toml"),
            &[
                "[agents]",
                "[agents.worktree]",
                "[agents.attention]",
                "[agents.commands]",
                "[agents.subagents]",
                "[agents.hibernate]",
            ][..],
        ),
        (
            root.join("crates/rimz/src/config/templates/loop.template.toml"),
            &["[tasks]"][..],
        ),
    ];
    let mut missing = Vec::new();
    for (path, sections) in required {
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        missing.extend(
            sections
                .iter()
                .filter(|section| !template_has_section_header(&text, section))
                .map(|section| format!("{}: {section}", path.display())),
        );
    }
    if missing.is_empty() {
        return Ok(());
    }
    bail!(
        "config templates are missing required sections: {}",
        missing.join(", ")
    );
}

/// Whether `section` (`[theme.display.popup]`) stands alone on a line of the
/// template, as a live header or a commented-out one (`# [agents]`,
/// `## [colors.primary]`). A comment that only mentions the section does not
/// count, so it cannot hide the section's removal.
fn template_has_section_header(text: &str, section: &str) -> bool {
    text.lines()
        .any(|line| line.trim().trim_start_matches('#').trim() == section)
}

fn ensure_presence_plugin_vendored(root: &Path) -> Result<()> {
    let wasm_path = crate::build::vendored_plugin_path(root);
    let bytes = match fs::read(&wasm_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            bail!(
                "{} is missing; run `cargo xtask plugin-refresh`",
                wasm_path.display()
            )
        }
        Err(err) => return Err(err).with_context(|| format!("reading {}", wasm_path.display())),
    };
    if bytes.is_empty() {
        bail!(
            "{} is empty; run `cargo xtask plugin-refresh`",
            wasm_path.display()
        );
    }
    if !crate::build::is_wasm_module(&bytes) {
        bail!(
            "{} is not a wasm module; run `cargo xtask plugin-refresh`",
            wasm_path.display()
        );
    }

    let provenance_path = crate::build::vendored_provenance_path(root);
    let provenance = crate::build::read_vendored_plugin_provenance(root).with_context(|| {
        format!(
            "{} is missing or invalid; run `cargo xtask plugin-refresh`",
            provenance_path.display()
        )
    })?;
    let source_sha256 = crate::build::presence_plugin_source_digest(root)?;
    let wasm_sha256 = crate::files::sha256_file(&wasm_path)?;
    ensure_presence_plugin_provenance_matches(
        &provenance,
        &source_sha256,
        &wasm_sha256,
        &provenance_path,
        &wasm_path,
    )?;

    let manifest_path = root.join("crates/rimz/Cargo.toml");
    let manifest_toml = fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    ensure_include_covers_build_inputs(&manifest_toml)?;
    Ok(())
}

fn ensure_presence_plugin_provenance_matches(
    provenance: &crate::build::PluginProvenance,
    source_sha256: &str,
    wasm_sha256: &str,
    provenance_path: &Path,
    wasm_path: &Path,
) -> Result<()> {
    if provenance.source_sha256 != source_sha256 {
        bail!(
            "{} is stale for crates/rimz-presence-zellij; run `cargo xtask plugin-refresh`",
            provenance_path.display()
        );
    }
    if provenance.wasm_sha256 != wasm_sha256 {
        bail!(
            "{} checksum does not match {}; run `cargo xtask plugin-refresh`",
            wasm_path.display(),
            provenance_path.display()
        );
    }
    Ok(())
}

const PACKAGED_BUILD_INPUTS: &[&str] = &[
    "/presence/rimz-presence-zellij.wasm",
    "/presence/rimz-presence-zellij.wasm.provenance.json",
    "/pricing/litellm-pricing.json",
    "/logos",
    "/keymaps",
];

/// The crate `include` allowlist packages only its entries, so build.rs inputs
/// and the files `include_str!` embeds from outside `src/` (the shipped
/// provider logos and the bundled keymaps) must be force-listed, or the
/// published crate drops them and either falls back at build time or fails to
/// compile.
fn ensure_include_covers_build_inputs(manifest_toml: &str) -> Result<()> {
    let manifest: toml::Value =
        toml::from_str(manifest_toml).context("parsing crates/rimz/Cargo.toml")?;
    let include: Vec<&str> = manifest
        .get("package")
        .and_then(|package| package.get("include"))
        .and_then(toml::Value::as_array)
        .map(|entries| entries.iter().filter_map(toml::Value::as_str).collect())
        .unwrap_or_default();

    for required in PACKAGED_BUILD_INPUTS {
        if !include.iter().any(|entry| entry == required) {
            bail!(
                "crates/rimz/Cargo.toml [package].include is missing {required}; \
                 add it or the published crate drops this build input"
            );
        }
    }
    Ok(())
}

fn ensure_pane_writes_wake_first(root: &Path, files: &[PathBuf]) -> Result<()> {
    let source = root.join("crates/rimz/src");
    let mux = source.join("mux");
    let mut violations = Vec::new();
    for path in files {
        if !path.starts_with(&source)
            || path.starts_with(&mux)
            || path.extension().and_then(OsStr::to_str) != Some("rs")
            || is_test_source_path(root, path)
        {
            continue;
        }
        let text = fs::read_to_string(path)?;
        let tests = inline_tests_lines(&text);
        // Blanked rather than dropped, so each block keeps its line number.
        let production = text
            .lines()
            .enumerate()
            .map(|(idx, line)| match &tests {
                Some(tests) if tests.contains(&(idx + 1)) => "",
                _ => line,
            })
            .collect::<Vec<_>>()
            .join("\n");
        for block in function_blocks(&production) {
            let Some(open) = block.body.find("PaneWriter::open(") else {
                continue;
            };
            let wakes_first = [
                "hibernate::wake_pane(",
                "hibernate::wake_pane_at(",
                "hibernate::wake_pane_in(",
            ]
            .iter()
            .any(|wake| block.body[..open].contains(wake));
            if !wakes_first {
                violations.push(format!(
                    "{}:{}: {}",
                    path.display(),
                    block.line,
                    block.signature.trim()
                ));
            }
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "pane writers must wake hibernating agents before opening transport in the same function\n{}",
        violations.join("\n")
    );
}

struct PaneCaptureMarker {
    relative_path: &'static str,
    marker: &'static str,
}

const PANE_CAPTURE_NEEDLE: &str = concat!("capture", "_pane(");

const PANE_CAPTURE_MARKERS: &[PaneCaptureMarker] = &[
    PaneCaptureMarker {
        relative_path: "crates/rimz/src/cli/agents_cmd/show.rs",
        marker: "// rimz-invariant: explicit-agent-show-capture",
    },
    PaneCaptureMarker {
        relative_path: "crates/rimz/src/cli/supervised/pane.rs",
        marker: "// rimz-invariant: run-failure-capture",
    },
    PaneCaptureMarker {
        relative_path: "crates/rimz/src/sidebar/refresh/sessions.rs",
        marker: "// rimz-invariant: turn-death-confirmation",
    },
];

fn line_calls_pane_primitive(line: &str, needle: &str) -> bool {
    line.match_indices(needle)
        .any(|(at, _)| !line[..at].trim_end().ends_with("fn"))
}

fn ensure_no_core_pane_auto_use(root: &Path, files: &[PathBuf]) -> Result<()> {
    let allowed_prefixes = [
        root.join("crates/rimz/src/cli/pane.rs"),
        root.join("crates/rimz/src/mux"),
        root.join("crates/rimz/tests"),
        root.join("docs"),
        root.join("xtask"),
    ];
    for needle in [
        PANE_CAPTURE_NEEDLE,
        concat!("send", "_keys("),
        concat!("send", "_key("),
    ] {
        let mut violations = Vec::new();
        for path in files {
            if allowed_prefixes
                .iter()
                .any(|prefix| path.starts_with(prefix))
            {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            let lines: Vec<&str> = text.lines().collect();
            for (idx, line) in lines.iter().enumerate() {
                if !line_calls_pane_primitive(line, needle) {
                    continue;
                }
                if needle == PANE_CAPTURE_NEEDLE
                    && idx > 0
                    && PANE_CAPTURE_MARKERS.iter().any(|allowed| {
                        path == &root.join(allowed.relative_path)
                            && lines[idx - 1].trim() == allowed.marker
                    })
                {
                    continue;
                }
                violations.push(format!("{}:{}: {}", path.display(), idx + 1, line.trim()));
            }
        }
        if !violations.is_empty() {
            bail!(
                "core paths must not auto-use pane capture/send primitives\n{}",
                violations.join("\n")
            );
        }
    }
    Ok(())
}

fn ensure_snapshot_json_writes_stay_in_produce(root: &Path, files: &[PathBuf]) -> Result<()> {
    let producer_root = root.join("crates/rimz/src/sidebar/produce");
    let source_root = root.join("crates/rimz/src");
    let snapshot_file = concat!("snapshot", ".json");
    let write_helper = concat!("write_temp_then_", "rename_cache");
    let mut violations = Vec::new();

    for path in files {
        // Unit-test modules write snapshot.json fixtures legitimately; exempt
        // both the inline-sized sibling (`tests.rs`) and the grown form a large
        // suite splits into (a `tests/` directory of concern modules).
        let in_test_module = path.file_name().and_then(OsStr::to_str) == Some("tests.rs")
            || path.components().any(|part| part.as_os_str() == "tests");
        if path.extension().and_then(OsStr::to_str) != Some("rs")
            || !path.starts_with(&source_root)
            || path.starts_with(&producer_root)
            || in_test_module
        {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        for block in function_blocks(&text) {
            if block.body.contains(snapshot_file)
                && (block.body.contains(write_helper)
                    || block.body.contains("std::fs::write")
                    || block.body.contains("fs::write"))
            {
                violations.push(format!(
                    "{}:{}: {}",
                    path.display(),
                    block.line,
                    block.signature.trim()
                ));
            }
        }
    }

    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "published pane-frame writes belong in sidebar::produce; realtime events must not patch snapshot.json\n{}",
        violations.join("\n")
    );
}

fn ensure_snapshot_projection_stays_quiet(root: &Path, files: &[PathBuf]) -> Result<()> {
    let snapshot_root = root.join("crates/rimz/src/store/snapshot");
    for needle in ["warn!(", "error!("] {
        ensure_no_match(
            files,
            needle,
            |path| !path.starts_with(&snapshot_root) || is_test_source_path(root, path),
            "store/snapshot projection re-folds per frame: diagnostics stay debug!-level (warn!/error! there floods the off-box channel per fold)",
        )?;
    }
    Ok(())
}

fn ensure_diag_writes_stay_in_diag(root: &Path, files: &[PathBuf]) -> Result<()> {
    let diag_module = root.join("crates/rimz/src/diag.rs");
    for needle in [concat!("diag.log", ".jsonl"), concat!("diag", "-frames")] {
        ensure_no_match(
            files,
            needle,
            |path| path == diag_module.as_path() || is_docs_or_xtask(root, path),
            "diagnostic log paths belong in crates/rimz/src/diag.rs; read one through DiagSink::under(..).log_path()",
        )?;
    }
    Ok(())
}

/// A rename over a symlink replaces it with a regular file, so a named
/// account's linked settings would silently become a private copy.
fn ensure_provider_files_follow_symlinks(root: &Path, files: &[PathBuf]) -> Result<()> {
    let agents = root.join("crates/rimz/src/agents");
    ensure_no_match(
        files,
        "write_bytes_atomically",
        |path| !path.starts_with(&agents) || path == agents.join("provider_file.rs"),
        "provider files are written through `agents::provider_file`, which follows symlinks",
    )
}

/// A provider home (and a shared mounted-login account's login directory) is an
/// account: host-side code resolves both from the login env it is handed
/// (`config_home`, or the adapter's own credential resolution for mounted login
/// files), never the process env, or a named account would read the default
/// home. Under `agents/`, only the ambient snapshot in `agents/login.rs` reads
/// the whole process env, so no home or login-home key escapes the per-key
/// needles through a snapshot map; tests may set up their own.
fn ensure_provider_homes_resolve_from_login_env(root: &Path, files: &[PathBuf]) -> Result<()> {
    let src = root.join("crates/rimz/src");
    let is_test = |path: &Path| {
        path.strip_prefix(&src).is_ok_and(path_has_tests_component)
            || path
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name == "tests.rs" || name.ends_with("_tests.rs"))
    };
    let message =
        "resolve provider homes through the login env (`agents::login`), not the process env";
    for key in [
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "DSH_HOME",
        "PI_CODING_AGENT_DIR",
        "PI_AGENT_DIR",
        "PI_CODING_AGENT_SESSION_DIR",
        "QWEN_HOME",
        "QODER_CONFIG_DIR",
        "QWEN_RUNTIME_DIR",
        "GROK_HOME",
        "GROK_AUTH_PATH",
        "HERMES_HOME",
        "MAVIS_DATA_DIR",
        "MINIMAX_DATA_DIR",
        "RIMZ_ANTIGRAVITY_HOME",
        "RIMZ_ANTIGRAVITY_LOGIN_HOME",
    ] {
        for read in [concat!("var", "(\""), concat!("var", "_os(\"")] {
            ensure_no_match(
                files,
                &format!("{read}{key}\""),
                |path| !path.starts_with(&src) || is_test(path),
                message,
            )?;
        }
    }
    let agents = src.join("agents");
    let ambient = agents.join("login.rs");
    for snapshot in [
        concat!("vars", "_os()"),
        concat!("env::", "vars()"),
        concat!("env::", "snapshot()"),
        concat!("env::", "frame_env()"),
    ] {
        ensure_no_match(
            files,
            snapshot,
            |path| !path.starts_with(&agents) || path == ambient || is_test(path),
            message,
        )?;
    }
    Ok(())
}

const PROCESS_ENV_ADMITTED_CALLERS: &[&str] = &[
    "crates/rimz/src/build_id.rs",
    "crates/rimz/src/child_process.rs",
    "crates/rimz/src/config/agents.rs",
    "crates/rimz/src/harness/launch.rs",
    "crates/rimz/src/hook_drain/apply.rs",
    "crates/rimz/src/mcp/server.rs",
    "crates/rimz/src/mcp_tools/mod.rs",
    "crates/rimz/src/proc/mod.rs",
    "crates/rimz/src/reload.rs",
    "crates/rimz/src/sandbox/bind_guard/linux.rs",
    "crates/rimz/src/sandbox/mod.rs",
    "crates/rimz/src/sidebar_pane/supervise.rs",
    "crates/rimz/src/testkit/mod.rs",
    "crates/rimz/src/web/ttyd.rs",
    "crates/rimz/src/worktree.rs",
];

fn collect_library_non_test_files(
    root: &Path,
    files: &[PathBuf],
) -> Result<Vec<(PathBuf, syn::File)>> {
    let src = root.join("crates/rimz/src");
    let cli = src.join("cli");
    let main_rs = src.join("main.rs");
    let bin_dir = src.join("bin");

    let mut parsed_files: Vec<(PathBuf, syn::File)> = Vec::new();
    let mut cfg_test_files: BTreeSet<PathBuf> = BTreeSet::new();
    let mut cfg_test_dirs: Vec<PathBuf> = Vec::new();

    for path in files {
        if path.extension().and_then(OsStr::to_str) != Some("rs")
            || !path.starts_with(&src)
            || path.starts_with(&cli)
            || path == &main_rs
            || path.starts_with(&bin_dir)
            || is_test_source_path(root, path)
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let parsed = syn::parse_file(&text)
            .with_context(|| format!("parsing {} for library path invariants", path.display()))?;
        collect_cfg_test_external_mods(
            path,
            &parsed.items,
            &mut cfg_test_files,
            &mut cfg_test_dirs,
        );
        parsed_files.push((path.clone(), parsed));
    }

    parsed_files.retain(|(path, _)| {
        !cfg_test_files.contains(path) && !cfg_test_dirs.iter().any(|dir| path.starts_with(dir))
    });
    Ok(parsed_files)
}

fn ensure_library_path_invariants(root: &Path, files: &[PathBuf]) -> Result<()> {
    let parsed_files = collect_library_non_test_files(root, files)?;
    check_library_uses_env_accessor(root, &parsed_files)?;
    check_library_uses_command_constructor(root, &parsed_files)?;
    Ok(())
}

#[cfg(test)]
fn ensure_library_uses_env_accessor(root: &Path, files: &[PathBuf]) -> Result<()> {
    let parsed_files = collect_library_non_test_files(root, files)?;
    check_library_uses_env_accessor(root, &parsed_files)
}

#[cfg(test)]
fn ensure_library_uses_command_constructor(root: &Path, files: &[PathBuf]) -> Result<()> {
    let parsed_files = collect_library_non_test_files(root, files)?;
    check_library_uses_command_constructor(root, &parsed_files)
}

fn check_library_uses_env_accessor(
    root: &Path,
    parsed_files: &[(PathBuf, syn::File)],
) -> Result<()> {
    let accessor = root.join("crates/rimz/src/utils/env.rs");

    let mut violations = Vec::new();
    for (path, parsed) in parsed_files {
        if path == &accessor {
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .ok()
            .and_then(Path::to_str)
            .unwrap_or_default();
        let allow_process = PROCESS_ENV_ADMITTED_CALLERS.contains(&relative);
        let mut visitor = LibraryPathVisitor {
            path,
            rule: EnvAccessorRule { allow_process },
            violations: &mut violations,
        };
        syn::visit::visit_file(&mut visitor, parsed);
    }

    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "library code must read env/cwd/temp_dir/which/absolute paths through crate::utils::env (and utils::env::process only from admitted callers)\n{}",
        violations.join("\n")
    );
}

fn check_library_uses_command_constructor(
    root: &Path,
    parsed_files: &[(PathBuf, syn::File)],
) -> Result<()> {
    let constructor = root.join("crates/rimz/src/child_process.rs");

    let mut violations = Vec::new();
    for (path, parsed) in parsed_files {
        if path == &constructor {
            continue;
        }
        let mut visitor = LibraryPathVisitor {
            path,
            rule: CommandConstructorRule::default(),
            violations: &mut violations,
        };
        syn::visit::visit_file(&mut visitor, parsed);
    }

    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "library code must construct child commands through crate::child_process::command (never direct Command::new or async process crates)\n{}",
        violations.join("\n")
    );
}

trait LibraryPathRule {
    fn check_segments(&self, segments: &[&str], in_use: bool) -> Option<&'static str>;

    fn on_use_rename(&mut self, _segments: &[&str], _ident: &str, _rename: &syn::Ident) {}

    fn check_qself(&self, _type_ident: &str, _method_ident: &str) -> Option<&'static str> {
        None
    }
}

struct EnvAccessorRule {
    allow_process: bool,
}

impl LibraryPathRule for EnvAccessorRule {
    fn check_segments(&self, segments: &[&str], in_use: bool) -> Option<&'static str> {
        if segments.len() >= 2 && segments[0] == "std" && segments[1] == "env" {
            Some("direct std::env access")
        } else if (in_use && segments == ["which"])
            || (segments.len() >= 2 && segments[0] == "which" && segments != ["which", "Error"])
        {
            Some("direct which call")
        } else if (segments.len() >= 3
            && segments[0] == "std"
            && segments[1] == "path"
            && segments[2] == "absolute")
            || segments == ["path", "absolute"]
        {
            Some("std::path::absolute reads process cwd")
        } else if (in_use && segments == ["tempfile"])
            || (segments.len() >= 2 && segments[0] == "tempfile")
        {
            Some("direct tempfile call reads process temp_dir")
        } else if matches!(segments[0], "dirs" | "dirs_next" | "directories" | "home")
            && (in_use || segments.len() >= 2)
        {
            Some("implicit home/env lookup crate")
        } else if !self.allow_process && segments.windows(2).any(|pair| pair == ["env", "process"])
        {
            Some("utils::env::process outside admitted callers")
        } else {
            None
        }
    }
}

#[derive(Default)]
struct CommandConstructorRule {
    command_aliases: BTreeSet<String>,
}

impl CommandConstructorRule {
    fn is_command_ident(&self, ident: &str) -> bool {
        ident == "Command" || self.command_aliases.contains(ident)
    }
}

impl LibraryPathRule for CommandConstructorRule {
    fn check_segments(&self, segments: &[&str], in_use: bool) -> Option<&'static str> {
        if segments.len() >= 2 && segments[0] == "tokio" && segments[1] == "process" {
            Some("direct tokio::process access")
        } else if (in_use && segments == ["async_process"])
            || (segments.len() >= 2 && segments[0] == "async_process")
        {
            Some("direct async_process access")
        } else if !in_use
            && segments.len() >= 2
            && segments[segments.len() - 1] == "new"
            && self.is_command_ident(segments[segments.len() - 2])
        {
            Some("direct Command::new outside child_process::command")
        } else {
            None
        }
    }

    fn on_use_rename(&mut self, segments: &[&str], ident: &str, rename: &syn::Ident) {
        if ident == "Command" && segments.len() >= 2 && segments[segments.len() - 2] == "process" {
            self.command_aliases.insert(rename.to_string());
        }
    }

    fn check_qself(&self, type_ident: &str, method_ident: &str) -> Option<&'static str> {
        (method_ident == "new" && self.is_command_ident(type_ident))
            .then_some("direct Command::new outside child_process::command")
    }
}

struct LibraryPathVisitor<'a, R> {
    path: &'a Path,
    rule: R,
    violations: &'a mut Vec<String>,
}

impl<R: LibraryPathRule> LibraryPathVisitor<'_, R> {
    fn check_segments(&mut self, segments: &[&str], line: usize, in_use: bool) {
        if segments.is_empty() {
            return;
        }
        if let Some(reason) = self.rule.check_segments(segments, in_use) {
            self.violations.push(format!(
                "{}:{line}: {reason}: {}",
                self.path.display(),
                segments.join("::")
            ));
        }
    }

    fn check_use_tree(&mut self, prefix: &mut Vec<String>, tree: &syn::UseTree) {
        match tree {
            syn::UseTree::Path(node) => {
                prefix.push(node.ident.to_string());
                self.check_use_tree(prefix, &node.tree);
                prefix.pop();
            }
            syn::UseTree::Name(node) => {
                let ident = node.ident.to_string();
                let pushed = ident != "self";
                if pushed {
                    prefix.push(ident);
                }
                let refs: Vec<&str> = prefix.iter().map(String::as_str).collect();
                self.check_segments(&refs, node.ident.span().start().line, true);
                if pushed {
                    prefix.pop();
                }
            }
            syn::UseTree::Rename(node) => {
                let ident = node.ident.to_string();
                let pushed = ident != "self";
                if pushed {
                    prefix.push(ident.clone());
                }
                let refs: Vec<&str> = prefix.iter().map(String::as_str).collect();
                self.rule.on_use_rename(&refs, &ident, &node.rename);
                self.check_segments(&refs, node.ident.span().start().line, true);
                if pushed {
                    prefix.pop();
                }
            }
            syn::UseTree::Glob(node) => {
                let refs: Vec<&str> = prefix.iter().map(String::as_str).collect();
                self.check_segments(&refs, node.star_token.span.start().line, true);
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.check_use_tree(prefix, item);
                }
            }
        }
    }

    fn scan_token_stream(&mut self, tokens: proc_macro2::TokenStream) {
        use proc_macro2::{Spacing, TokenTree};

        let items: Vec<TokenTree> = tokens.into_iter().collect();
        let mut idx = 0;
        while idx < items.len() {
            match &items[idx] {
                TokenTree::Group(group) => {
                    self.scan_token_stream(group.stream());
                    idx += 1;
                }
                TokenTree::Ident(first) => {
                    let line = first.span().start().line;
                    let mut segments = vec![first.to_string()];
                    idx += 1;
                    while idx + 2 < items.len() {
                        let is_colons = matches!(
                            (&items[idx], &items[idx + 1]),
                            (TokenTree::Punct(a), TokenTree::Punct(b))
                                if a.as_char() == ':'
                                    && a.spacing() == Spacing::Joint
                                    && b.as_char() == ':'
                        );
                        if !is_colons {
                            break;
                        }
                        if let TokenTree::Ident(next) = &items[idx + 2] {
                            segments.push(next.to_string());
                            idx += 3;
                        } else {
                            break;
                        }
                    }
                    if segments.len() >= 2 {
                        let refs: Vec<&str> = segments.iter().map(String::as_str).collect();
                        self.check_segments(&refs, line, false);
                    }
                }
                _ => idx += 1,
            }
        }
    }
}

impl<'ast, R: LibraryPathRule> syn::visit::Visit<'ast> for LibraryPathVisitor<'_, R> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        if is_cfg_test_only(item_attrs(item)) {
            return;
        }
        if let syn::Item::Use(item_use) = item {
            let mut prefix = Vec::new();
            self.check_use_tree(&mut prefix, &item_use.tree);
            return;
        }
        syn::visit::visit_item(self, item);
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        if is_cfg_test_only(impl_item_attrs(item)) {
            return;
        }
        syn::visit::visit_impl_item(self, item);
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        if is_cfg_test_only(&field.attrs) {
            return;
        }
        syn::visit::visit_field(self, field);
    }

    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        if is_cfg_test_only(stmt_attrs(stmt)) {
            return;
        }
        syn::visit::visit_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        if is_cfg_test_only(expr_attrs(expr)) {
            return;
        }
        syn::visit::visit_expr(self, expr);
    }

    fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
        if let Some(qself) = &expr.qself
            && let syn::Type::Path(type_path) = qself.ty.as_ref()
            && let Some(type_last) = type_path.path.segments.last()
            && let Some(path_last) = expr.path.segments.last()
            && let Some(reason) = self
                .rule
                .check_qself(&type_last.ident.to_string(), &path_last.ident.to_string())
        {
            self.violations.push(format!(
                "{}:{}: {reason}: <{}>::{}",
                self.path.display(),
                path_last.ident.span().start().line,
                type_last.ident,
                path_last.ident
            ));
        }
        syn::visit::visit_expr_path(self, expr);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if let Some(first) = path.segments.first() {
            let owned: Vec<String> = path
                .segments
                .iter()
                .map(|seg| seg.ident.to_string())
                .collect();
            let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
            self.check_segments(&refs, first.ident.span().start().line, false);
        }
        syn::visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.visit_path(&mac.path);
        self.scan_token_stream(mac.tokens.clone());
    }
}

fn collect_cfg_test_external_mods(
    parent_file: &Path,
    items: &[syn::Item],
    files: &mut BTreeSet<PathBuf>,
    dirs: &mut Vec<PathBuf>,
) {
    let Some(base_dir) = module_child_dir(parent_file) else {
        return;
    };
    for item in items {
        let syn::Item::Mod(item_mod) = item else {
            continue;
        };
        if item_mod.content.is_none() && is_cfg_test_only(&item_mod.attrs) {
            let name = item_mod.ident.to_string();
            files.insert(base_dir.join(format!("{name}.rs")));
            dirs.push(base_dir.join(name));
        }
    }
}

fn module_child_dir(parent_file: &Path) -> Option<PathBuf> {
    let dir = parent_file.parent()?;
    let stem = parent_file.file_stem()?.to_str()?;
    if matches!(stem, "mod" | "lib" | "main") {
        Some(dir.to_path_buf())
    } else {
        Some(dir.join(stem))
    }
}

fn is_cfg_test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let Ok(meta) = attr.parse_args::<syn::Meta>() else {
            return false;
        };
        cfg_meta_requires_test(&meta)
    })
}

fn cfg_meta_requires_test(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) if list.path.is_ident("all") => {
            let Ok(nested) = list.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            ) else {
                return false;
            };
            nested.iter().any(cfg_meta_requires_test)
        }
        _ => false,
    }
}

fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(i) => &i.attrs,
        syn::Item::Enum(i) => &i.attrs,
        syn::Item::ExternCrate(i) => &i.attrs,
        syn::Item::Fn(i) => &i.attrs,
        syn::Item::ForeignMod(i) => &i.attrs,
        syn::Item::Impl(i) => &i.attrs,
        syn::Item::Macro(i) => &i.attrs,
        syn::Item::Mod(i) => &i.attrs,
        syn::Item::Static(i) => &i.attrs,
        syn::Item::Struct(i) => &i.attrs,
        syn::Item::Trait(i) => &i.attrs,
        syn::Item::TraitAlias(i) => &i.attrs,
        syn::Item::Type(i) => &i.attrs,
        syn::Item::Union(i) => &i.attrs,
        syn::Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

fn impl_item_attrs(item: &syn::ImplItem) -> &[syn::Attribute] {
    match item {
        syn::ImplItem::Const(i) => &i.attrs,
        syn::ImplItem::Fn(i) => &i.attrs,
        syn::ImplItem::Type(i) => &i.attrs,
        syn::ImplItem::Macro(i) => &i.attrs,
        _ => &[],
    }
}

fn stmt_attrs(stmt: &syn::Stmt) -> &[syn::Attribute] {
    match stmt {
        syn::Stmt::Local(s) => &s.attrs,
        syn::Stmt::Item(i) => item_attrs(i),
        syn::Stmt::Expr(e, _) => expr_attrs(e),
        syn::Stmt::Macro(m) => &m.attrs,
    }
}

fn expr_attrs(expr: &syn::Expr) -> &[syn::Attribute] {
    match expr {
        syn::Expr::Array(e) => &e.attrs,
        syn::Expr::Assign(e) => &e.attrs,
        syn::Expr::Async(e) => &e.attrs,
        syn::Expr::Await(e) => &e.attrs,
        syn::Expr::Binary(e) => &e.attrs,
        syn::Expr::Block(e) => &e.attrs,
        syn::Expr::Break(e) => &e.attrs,
        syn::Expr::Call(e) => &e.attrs,
        syn::Expr::Cast(e) => &e.attrs,
        syn::Expr::Closure(e) => &e.attrs,
        syn::Expr::Const(e) => &e.attrs,
        syn::Expr::Continue(e) => &e.attrs,
        syn::Expr::Field(e) => &e.attrs,
        syn::Expr::ForLoop(e) => &e.attrs,
        syn::Expr::Group(e) => &e.attrs,
        syn::Expr::If(e) => &e.attrs,
        syn::Expr::Index(e) => &e.attrs,
        syn::Expr::Infer(e) => &e.attrs,
        syn::Expr::Let(e) => &e.attrs,
        syn::Expr::Lit(e) => &e.attrs,
        syn::Expr::Loop(e) => &e.attrs,
        syn::Expr::Macro(e) => &e.attrs,
        syn::Expr::Match(e) => &e.attrs,
        syn::Expr::MethodCall(e) => &e.attrs,
        syn::Expr::Paren(e) => &e.attrs,
        syn::Expr::Path(e) => &e.attrs,
        syn::Expr::Range(e) => &e.attrs,
        syn::Expr::RawAddr(e) => &e.attrs,
        syn::Expr::Reference(e) => &e.attrs,
        syn::Expr::Repeat(e) => &e.attrs,
        syn::Expr::Return(e) => &e.attrs,
        syn::Expr::Struct(e) => &e.attrs,
        syn::Expr::Try(e) => &e.attrs,
        syn::Expr::TryBlock(e) => &e.attrs,
        syn::Expr::Tuple(e) => &e.attrs,
        syn::Expr::Unary(e) => &e.attrs,
        syn::Expr::Unsafe(e) => &e.attrs,
        syn::Expr::While(e) => &e.attrs,
        syn::Expr::Yield(e) => &e.attrs,
        _ => &[],
    }
}

struct FunctionBlock<'a> {
    line: usize,
    signature: &'a str,
    body: String,
}

fn function_blocks(text: &str) -> Vec<FunctionBlock<'_>> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut idx = 0;
    while idx < lines.len() {
        let line = lines[idx];
        if !line.contains("fn ") {
            idx += 1;
            continue;
        }

        let start = idx;
        let mut body = String::new();
        let mut depth = 0_i32;
        let mut saw_open = false;
        while idx < lines.len() {
            let current = lines[idx];
            body.push_str(current);
            body.push('\n');
            for ch in current.chars() {
                match ch {
                    '{' => {
                        depth += 1;
                        saw_open = true;
                    }
                    '}' if saw_open => depth -= 1,
                    _ => {}
                }
            }
            idx += 1;
            if saw_open && depth <= 0 {
                break;
            }
        }
        blocks.push(FunctionBlock {
            line: start + 1,
            signature: line,
            body,
        });
    }
    blocks
}

/// An inline `mod tests { … }` past this many lines moves to a sibling
/// `tests.rs` (`#[cfg(test)] mod tests;`) per
/// docs/contributing/rust-conventions.md#tests.
const INLINE_TESTS_MAX_LINES: usize = 500;

/// The 1-based lines of a file's top-level inline `mod tests { … }`, from its
/// `mod` keyword to its closing brace. Read from parsed syntax, so a fixture
/// string holding `mod tests {` is never taken for the module; a file syn
/// cannot parse has none. rustfmt writes the module's opening line as exactly
/// `mod tests {`, so only a file holding that line is parsed.
fn inline_tests_lines(text: &str) -> Option<RangeInclusive<usize>> {
    if !text.lines().any(|line| line == "mod tests {") {
        return None;
    }
    syn::parse_file(text)
        .ok()?
        .items
        .into_iter()
        .find_map(|item| {
            let syn::Item::Mod(item) = item else {
                return None;
            };
            let (brace, _) = item.content.as_ref().filter(|_| item.ident == "tests")?;
            Some(item.mod_token.span.start().line..=brace.span.close().end().line)
        })
}

fn ensure_inline_tests_stay_small(files: &[PathBuf]) -> Result<()> {
    let mut violations = Vec::new();
    for path in files {
        if path.extension().and_then(OsStr::to_str) != Some("rs") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let Some(tests) = inline_tests_lines(&text) else {
            continue;
        };
        let span = tests.clone().count();
        if span > INLINE_TESTS_MAX_LINES {
            violations.push(format!(
                "{}:{}: inline tests module spans {span} lines",
                path.display(),
                tests.start(),
            ));
        }
    }
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "inline tests modules past {INLINE_TESTS_MAX_LINES} lines move to a sibling tests.rs — see docs/contributing/rust-conventions.md#tests\n{}",
        violations.join("\n")
    );
}

/// `.config/nextest.toml` puts a deep journey in its live-mux group, with the
/// group's thread cap and retry budget, by the backend prefix of its name.
fn ensure_deep_journeys_name_their_backend(root: &Path) -> Result<()> {
    let path = root.join("crates/rimz/tests/integration/journey/deep.rs");
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let violations = unprefixed_deep_journeys(&text);
    if violations.is_empty() {
        return Ok(());
    }
    bail!(
        "a deep journey test is named tmux_… or zellij_… so .config/nextest.toml schedules it in that backend's live group\n{}",
        violations
            .iter()
            .map(|(line, name)| format!("{}:{line}: {name}", path.display()))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

fn unprefixed_deep_journeys(text: &str) -> Vec<(usize, &str)> {
    let mut lines = text.lines().enumerate();
    let mut violations = Vec::new();
    while let Some((_, line)) = lines.next() {
        if line != "#[test]" {
            continue;
        }
        let Some((idx, name)) = lines.by_ref().find_map(|(idx, line)| {
            let name = line.strip_prefix("fn ")?.split('(').next()?;
            Some((idx, name))
        }) else {
            break;
        };
        if !name.starts_with("tmux_") && !name.starts_with("zellij_") {
            violations.push((idx + 1, name));
        }
    }
    violations
}

#[cfg(test)]
mod tests;
