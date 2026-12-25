//! The query, `check`, and `show` verbs run from a directory against the room's language
//! servers, answering the text `rimz lsp` prints and the exit code it ends with. The caller
//! presents the text and ends the process; nothing here writes stdout or exits.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use anyhow::Result;

use super::check;
use super::query::{self, ListOptions, QueryErr, Verb};
use super::{registry, usage};

/// The checkout a call queries, its language servers, and the room usage log it counts in.
pub struct QueryContext {
    pub(super) root: PathBuf,
    pub(super) entries: Vec<registry::Entry>,
    pub(super) servers: BTreeMap<String, crate::config::LspServerConfig>,
    pub(super) held_servers: BTreeMap<String, crate::trust::HeldItemRefusal>,
    pub(super) usage: Option<usage::Log>,
    /// The call's directory below `root`, which relative targets resolve against.
    pub(super) folder: PathBuf,
    pub(super) dir: PathBuf,
    pub(super) server: Option<String>,
    pub(super) surface: query::Surface,
}

/// The checkout `cwd` lies in, the launch repository root owning its config and trust, the
/// registry, and the configuration reconcile and revive read.
struct Checkout {
    root: PathBuf,
    project: PathBuf,
    entries: Vec<registry::Entry>,
    servers: BTreeMap<String, crate::config::LspServerConfig>,
    held_servers: BTreeMap<String, crate::trust::HeldItemRefusal>,
    machine: crate::config::MachineConfig,
    runtime: crate::RuntimePaths,
}

impl Checkout {
    /// Resolve the checkout `cwd` lies in among `entries` and read effective config, trust, and
    /// runtime paths from that checkout's launch repository root. `fallback_root` supplies the
    /// checkout root only when no registered checkout encloses `cwd` (an explicit `--root`).
    fn resolve(
        cwd: &Path,
        fallback_root: Option<&Path>,
        entries: Vec<registry::Entry>,
    ) -> Result<Self> {
        let named = registry::enclosing_checkout(cwd, &entries).or(fallback_root);
        let workspace = crate::workspace::WorkspaceResolver::resolve(named.unwrap_or(cwd), None)?;
        let root = named.map_or_else(|| workspace.worktree_root.clone(), Path::to_owned);
        let project = workspace.launch_repo_root().to_owned();
        let machine = crate::config::MachineConfig::load()?;
        let config = crate::config::effective::load(&machine, &project)?;
        let runtime = crate::RuntimePaths::for_project_root(&workspace.project_root)?;
        Ok(Self {
            root,
            project,
            entries,
            servers: config.lsp_servers,
            held_servers: config.held_lsp_servers,
            machine,
            runtime,
        })
    }

    /// Reconcile live brokers against effective config and trust (stale and untrusted at this
    /// checkout, untrusted across every checkout of the project), respawn a dormant broker for
    /// each lost leased row still configured, reread when either acts, and drop trust-affected
    /// rows and dead unconfigured rows at this checkout so queries never route to them.
    fn reconcile_and_revive(mut self) -> Result<Self> {
        let report = super::reconcile::run_logging(
            super::reconcile::Scope::Checkout {
                checkout: &self.root,
                project: &self.project,
            },
            &self.servers,
            &self.held_servers,
            "before query",
        );
        let revived = super::admission::revive(&super::admission::AdmissionRequest {
            root: &self.root,
            project: &self.project,
            servers: &self.servers,
            held_servers: &self.held_servers,
            policy: &self.machine.lsp,
            runtime: &self.runtime,
        })?;
        if !report.stopped.is_empty() || revived {
            self.entries = registry::read_entries()?;
        }
        self.entries.retain(|entry| {
            if entry.root != self.root {
                return true;
            }
            if super::reconcile::classify(entry, &self.servers, &self.held_servers)
                == super::reconcile::Disposition::Untrusted
            {
                return false;
            }
            self.servers.contains_key(&entry.server)
                || entry.broker_is_alive()
                || registry::is_live(entry)
        });
        Ok(self)
    }
}

/// A `server` no configured or registered language server is named.
#[derive(Debug, thiserror::Error)]
#[error("no language server named {server}; configured: {configured}")]
pub struct UnknownServer {
    server: String,
    configured: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ServerSelectErr {
    #[error(transparent)]
    Held(#[from] crate::trust::HeldItemRefusal),
    #[error(transparent)]
    Unknown(#[from] UnknownServer),
}

/// What a verb answered beyond its text: the exit code its outcomes rank to, the error of a call
/// on one target that failed (which ends the answer in its place), and whether every target in a
/// multi-target batch failed on a server condition (exits 3 or 4).
pub struct Answered {
    pub code: i32,
    pub error: Option<QueryErr>,
    batch_server_failure: bool,
}

impl Answered {
    /// The error text an MCP caller reports as `Failure`, or `None` when the call stays text:
    /// a lone-target error, or the per-target text of a batch where every target hit a server
    /// condition (`QueryErr::server_error`, exits 3 and 4).
    pub fn failure_text(&self, text: &str) -> Option<String> {
        if let Some(error) = &self.error {
            return Some(error.to_string());
        }
        self.batch_server_failure
            .then(|| text.trim_end().to_owned())
    }
}

impl QueryContext {
    /// Open the checkout `dir` (or `root_override`) lies in, reviving its admitted servers.
    /// Effective config and trust follow that checkout's launch repository root; `root_override`
    /// selects the lookup path and usage room, and `pinned_room` counts usage when no override is
    /// given.
    pub fn open(
        dir: &Path,
        root_override: Option<PathBuf>,
        pinned_room: Option<PathBuf>,
        server: Option<String>,
        surface: query::Surface,
    ) -> Result<Self> {
        let cwd = std::fs::canonicalize(root_override.clone().unwrap_or_else(|| dir.to_owned()))?;
        let fallback = root_override.as_ref().map(|_| cwd.as_path());
        let Checkout {
            root,
            project,
            entries,
            servers,
            held_servers,
            ..
        } = Checkout::resolve(&cwd, fallback, registry::read_entries()?)?.reconcile_and_revive()?;
        // The participant ladder departs from `resolve` only to follow a verified pane pin.
        let room = match root_override {
            None => pinned_room.unwrap_or(project),
            Some(_) => cwd,
        };
        let folder = query_folder(&root, std::fs::canonicalize(dir));
        let context = Self {
            root,
            entries,
            servers,
            held_servers,
            usage: room_usage(&room),
            folder,
            dir: dir.to_owned(),
            server,
            surface,
        };
        context.validate_server(context.server.as_deref())?;
        Ok(context)
    }

    /// Reconcile live brokers and respawn a dormant broker for each lost leased row of the
    /// checkout `cwd` lies in, the step [`QueryContext::open`] takes, for `rimz lsp status`,
    /// which then reads the registry. A configuration the checkout cannot read skips the step,
    /// as status's other configuration reads are best-effort; a registry read or a broker spawn
    /// that fails is the error.
    pub fn revive_lost(cwd: &Path) -> Result<()> {
        let entries = registry::read_entries()?;
        let Ok(checkout) = Checkout::resolve(cwd, None, entries) else {
            return Ok(());
        };
        checkout.reconcile_and_revive().map(drop)
    }

    fn validate_server(&self, server: Option<&str>) -> std::result::Result<(), ServerSelectErr> {
        let Some(server) = server else {
            return Ok(());
        };
        if let Some(refusal) = self.held_servers.get(server) {
            return Err(ServerSelectErr::Held(refusal.clone()));
        }
        validate_server_name(
            server,
            self.servers.keys().map(String::as_str),
            self.entries.iter().filter(|entry| entry.root == self.root),
        )
        .map_err(ServerSelectErr::Unknown)
    }
}

/// Refuse a `server` named by neither `configured` nor `registered`.
pub fn validate_server_name<'a>(
    server: &str,
    configured: impl Iterator<Item = &'a str>,
    registered: impl Iterator<Item = &'a registry::Entry>,
) -> Result<(), UnknownServer> {
    let names: std::collections::BTreeSet<_> = configured
        .chain(registered.map(|entry| entry.server.as_str()))
        .collect();
    if names.contains(server) {
        return Ok(());
    }
    let configured = if names.is_empty() {
        "none configured".to_owned()
    } else {
        names
            .into_iter()
            .map(crate::packs::one_line)
            .collect::<Vec<_>>()
            .join(", ")
    };
    Err(UnknownServer {
        server: server.to_owned(),
        configured,
    })
}

/// The part of the canonical `dir` below `root`, or nothing when it lies elsewhere.
fn query_folder(root: &Path, dir: std::io::Result<PathBuf>) -> PathBuf {
    dir.ok()
        .and_then(|dir| dir.strip_prefix(root).ok().map(Path::to_owned))
        .unwrap_or_default()
}

/// The usage log of the room at `room`, the one `rimz lsp list` reads.
fn room_usage(room: &Path) -> Option<usage::Log> {
    match crate::StatePaths::for_project_root(room) {
        Ok(paths) => Some(usage::Log::new(&paths)),
        Err(error) => {
            tracing::debug!(%error, "cannot resolve language-server usage room");
            None
        }
    }
}

/// The exit code of two outcomes together: the more telling of `current` and `next`.
pub fn exit_rank(current: i32, next: i32) -> i32 {
    [3, 4, 1, 7, 6, 5, 0]
        .into_iter()
        .find(|code| *code == current || *code == next)
        .unwrap_or(0)
}

pub(super) struct Asker<'a> {
    context: &'a QueryContext,
    kind: &'a str,
    server_hint: Option<query::Surface>,
    failures: BTreeMap<String, (query::ServerErr, bool)>,
}

impl<'a> Asker<'a> {
    pub(super) fn new(
        context: &'a QueryContext,
        kind: &'a str,
        server_hint: Option<query::Surface>,
    ) -> Self {
        Self {
            context,
            kind,
            server_hint,
            failures: BTreeMap::new(),
        }
    }

    pub(super) fn select(
        &self,
        path: Option<&Path>,
    ) -> std::result::Result<registry::Entry, QueryErr> {
        query::select(
            &self.context.root,
            &self.context.entries,
            &self.context.servers,
            self.context.server.as_deref(),
            path,
            self.server_hint,
        )
    }

    fn replay(&self, entry: &registry::Entry, counted: bool) -> Option<QueryErr> {
        let (error, asked) = self.failures.get(&entry.server)?;
        let result = Err(error.clone().into());
        if counted
            && *asked
            && let Some(usage) = &self.context.usage
        {
            usage.record(entry, self.kind, &result);
        }
        result.err()
    }

    pub(super) fn ask(
        &mut self,
        entry: &registry::Entry,
        counted: bool,
        request: impl FnOnce() -> std::result::Result<query::Output, QueryErr>,
    ) -> std::result::Result<query::Output, QueryErr> {
        match self.replay(entry, counted) {
            Some(error) => Err(error),
            None => self.send(entry, counted, request),
        }
    }

    fn send(
        &mut self,
        entry: &registry::Entry,
        counted: bool,
        request: impl FnOnce() -> std::result::Result<query::Output, QueryErr>,
    ) -> std::result::Result<query::Output, QueryErr> {
        let result = request();
        if counted && let Some(usage) = &self.context.usage {
            usage.record(entry, self.kind, &result);
        }
        if let Err(error) = &result
            && let Some(error) = error.server_error()
        {
            self.failures
                .insert(entry.server.clone(), (error.clone(), true));
        }
        result
    }

    pub(super) fn ask_file(
        &mut self,
        extension: &str,
        select: impl FnOnce(&Self) -> std::result::Result<registry::Entry, QueryErr>,
        request: impl FnOnce(&registry::Entry) -> std::result::Result<query::Output, QueryErr>,
    ) -> std::result::Result<query::Output, QueryErr> {
        let mut candidates = query::matching_entries(
            &self.context.root,
            &self.context.entries,
            &self.context.servers,
            self.context.server.as_deref(),
            Some(extension),
        );
        let server = candidates.next().filter(|_| candidates.next().is_none());
        if let Some(server) = server
            && let Some(error) = self.replay(server, true)
        {
            return Err(error);
        }
        match select(self) {
            Ok(selected) => self.send(&selected, true, || request(&selected)),
            Err(error) => {
                if let Some(server) = server
                    && let Some(error) = error.server_error()
                {
                    self.failures
                        .insert(server.server.clone(), (error.clone(), false));
                }
                Err(error)
            }
        }
    }
}

/// Ask `verb` of each target in turn, handing `emit` each target's text as it is answered,
/// headed by the target when there are several. A lone target's failure ends the answer as
/// its `error`.
pub fn query(
    context: &QueryContext,
    verb: Verb,
    targets: &[String],
    json: bool,
    options: ListOptions,
    mut emit: impl FnMut(&str) -> Result<()>,
) -> Result<Answered> {
    let kind: String = serde_json::from_value(serde_json::to_value(verb)?)?;
    let root = &context.root;
    let folder = &context.folder;
    let multiple = targets.len() > 1;
    let mut all_server_failed = multiple;
    let mut asker = Asker::new(context, &kind, Some(context.surface));
    let mut code = 0;
    let mut values = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        let result = (|| {
            let target = match query::Target::locate(verb, target, root, folder) {
                Ok(target) => target,
                Err(super::LspErr::MissingColumn { path, line, .. }) => {
                    let path = query::typed_path(root, folder, &path)?;
                    let outline = asker
                        .select(Some(&path))
                        .ok()
                        .and_then(|entry| {
                            asker
                                .ask(&entry, false, || {
                                    query::execute(
                                        &entry,
                                        Verb::Symbols,
                                        &query::Target::File(path.clone()),
                                    )
                                })
                                .ok()
                        })
                        .and_then(|output| match output {
                            query::Output::Answer { result, .. } => Some(result),
                            _ => None,
                        });
                    return Err(query::missing_column(root, &path, line, outline));
                }
                Err(error) => return Err(error.into()),
            };
            let entry = asker.select(target.path())?;
            let output = asker.ask(&entry, true, || query::execute(&entry, verb, &target))?;
            Ok::<_, QueryErr>((entry, output))
        })();
        let text = match result {
            Err(error) => {
                if !multiple {
                    return Ok(Answered {
                        code,
                        error: Some(error),
                        batch_server_failure: false,
                    });
                }
                all_server_failed &= error.server_error().is_some();
                code = exit_rank(code, error.exit_code());
                if json {
                    values.push(serde_json::json!({
                        "target": target, "outcome": "error", "exit": error.exit_code(),
                        "error": error.to_string(),
                    }));
                    continue;
                }
                format!("error: {error}\n")
            }
            Ok((entry, output)) => {
                all_server_failed = false;
                code = exit_rank(code, output.exit_code());
                let output = match output {
                    query::Output::Answer {
                        result,
                        document_uri,
                    } if json => query::Output::Answer {
                        result: query::json_targets(verb, root, document_uri.as_deref(), result)?,
                        document_uri,
                    },
                    output => output,
                };
                if multiple && json {
                    let mut value = query::outcome_json(root, &output)?;
                    value["target"] = target.clone().into();
                    value["exit"] = output.exit_code().into();
                    values.push(value);
                    continue;
                }
                let dirty = query::dirty_documents(&entry);
                match output {
                    query::Output::Answer { result, .. } if json => {
                        format!("{}\n", serde_json::to_string_pretty(&result)?)
                    }
                    query::Output::Answer {
                        result,
                        document_uri,
                    } => query::render(
                        context.surface,
                        verb,
                        root,
                        document_uri.as_deref(),
                        result,
                        options,
                        &dirty,
                        |path| {
                            query::classification_outline(&entry, path).map_err(|error| match error
                            {
                                QueryErr::Failed(error) => error,
                                error => super::LspErr::Protocol(error.to_string()),
                            })
                        },
                    )?,
                    output => query::render_outcome(root, &output, json)?,
                }
            }
        };
        if multiple {
            emit(&format!(
                "{}==> {target} <==\n",
                if index == 0 { "" } else { "\n" }
            ))?;
        }
        emit(&text)?;
    }
    if multiple && json {
        emit(&format!("{}\n", serde_json::to_string_pretty(&values)?))?;
    }
    Ok(Answered {
        code,
        error: None,
        batch_server_failure: all_server_failed,
    })
}

enum ExpandedTarget {
    File(PathBuf),
    Error(PathBuf, QueryErr),
}

fn read_markdown_files(dir: &Path) -> std::io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if Path::new(&name).extension() == Some(OsStr::new("md")) && entry.path().is_file() {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn expand_check_targets(dir: &Path, files: &[PathBuf]) -> (Vec<ExpandedTarget>, bool) {
    let mut expanded = Vec::new();
    let mut has_dir = false;
    for arg in files {
        let resolved = dir.join(arg);
        if !arg.as_os_str().is_empty()
            && std::fs::metadata(&resolved).is_ok_and(|meta| meta.is_dir())
        {
            has_dir = true;
            match read_markdown_files(&resolved) {
                Ok(names) => {
                    for name in names {
                        expanded.push(ExpandedTarget::File(arg.join(name)));
                    }
                }
                Err(error) => {
                    let io_error = std::io::Error::new(
                        error.kind(),
                        format!("cannot read {}: {error}", arg.display()),
                    );
                    expanded.push(ExpandedTarget::Error(
                        arg.clone(),
                        QueryErr::from(super::LspErr::from(io_error)),
                    ));
                }
            }
        } else {
            expanded.push(ExpandedTarget::File(arg.clone()));
        }
    }
    (expanded, has_dir)
}

pub fn check(
    context: &QueryContext,
    files: &[PathBuf],
    json: bool,
    fix: bool,
    mut emit: impl FnMut(&str) -> Result<()>,
) -> Result<Answered> {
    let (expanded, has_dir) = expand_check_targets(&context.dir, files);
    let check_files: Vec<PathBuf> = expanded
        .iter()
        .filter_map(|target| match target {
            ExpandedTarget::File(path) => Some(path.clone()),
            ExpandedTarget::Error(_, _) => None,
        })
        .collect();
    let reports = match check::run(context, &check_files, fix) {
        Ok(reports) => reports,
        Err(error) => {
            return Ok(Answered {
                code: 0,
                error: Some(error),
                batch_server_failure: false,
            });
        }
    };
    let multiple = files.len() > 1 || has_dir;
    let mut all_server_failed = multiple && !expanded.is_empty();
    let mut code = 0;
    let mut values = Vec::new();
    let mut reports = reports.into_iter();
    for target in expanded {
        let (file, result) = match target {
            ExpandedTarget::File(path) => {
                let Some(result) = reports.next() else {
                    break;
                };
                (path, result)
            }
            ExpandedTarget::Error(path, error) => (path, Err(error)),
        };
        match result {
            Ok(report) => {
                all_server_failed = false;
                code = exit_rank(code, report.exit_code());
                if multiple && json {
                    let mut value = serde_json::to_value(&report)?;
                    value["exit"] = report.exit_code().into();
                    values.push(value);
                } else {
                    emit(&report.render(json)?)?;
                }
            }
            Err(error) => {
                if !multiple {
                    return Ok(Answered {
                        code,
                        error: Some(error),
                        batch_server_failure: false,
                    });
                }
                all_server_failed &= error.server_error().is_some();
                code = exit_rank(code, error.exit_code());
                if json {
                    values.push(serde_json::json!({
                        "notes": file.display().to_string(),
                        "exit": error.exit_code(),
                        "error": error.to_string(),
                    }));
                } else {
                    emit(&format!("{}  error  {error}\n", file.display()))?;
                }
            }
        }
    }
    if multiple && json {
        emit(&format!("{}\n", serde_json::to_string_pretty(&values)?))?;
    }
    Ok(Answered {
        code,
        error: None,
        batch_server_failure: all_server_failed,
    })
}

/// What `show` read: its blocks as one text, the exit code they rank to, and the MCP failure text:
/// when one anchor gave one block that shows no code (a nonzero exit), that block, or when a
/// multi-anchor batch's every block failed on a server condition (exits 3 or 4), the whole
/// per-target text.
pub struct Shown {
    pub text: String,
    pub code: i32,
    pub error: Option<String>,
}

/// Show the code each of `anchors` names, as one text with a blank line between blocks.
pub fn show(context: &QueryContext, anchors: &[String], full: bool) -> super::Result<Shown> {
    let blocks = check::show(context, anchors, full)?;
    let mut text = String::new();
    let mut code = 0;
    for (index, (block, exit)) in blocks.iter().enumerate() {
        if index > 0 {
            text.push('\n');
        }
        text.push_str(block);
        code = exit_rank(code, *exit);
    }
    let error = match (anchors, blocks.as_slice()) {
        ([_], [(block, 1..)]) => Some(block.trim_end().to_owned()),
        ([_, _, ..], [_, ..]) if blocks.iter().all(|(_, exit)| matches!(*exit, 3 | 4)) => {
            Some(text.trim_end().to_owned())
        }
        _ => None,
    };
    Ok(Shown { text, code, error })
}

#[cfg(test)]
mod tests;
