#![allow(dead_code)]

pub(crate) mod classify;

use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::sync::OnceLock;

use clap::CommandFactory as _;

use crate::cli::Cli;
use crate::cli::complete::CompleterId;
use crate::cli::help::Heading;

#[allow(unused_imports)]
pub(crate) use classify::{ExcludedCommand, FlagOverride, RunKind, TerminalAfter};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Domain {
    Flag,
    NegatableFlag,
    PossibleValues,
    AgentRef,
    AgentSpec,
    Worktree,
    Completer,
    Number,
    Duration,
    Path,
    Text,
    Passthrough,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArgSpec {
    pub(crate) id: String,
    pub(crate) long: Option<String>,
    pub(crate) short: Option<char>,
    pub(crate) help: Option<String>,
    pub(crate) value_name: Option<String>,
    pub(crate) positional_index: Option<usize>,
    pub(crate) required: bool,
    pub(crate) multiple: bool,
    pub(crate) takes_value: bool,
    pub(crate) default: Option<String>,
    pub(crate) possible_values: Vec<String>,
    pub(crate) negation_pair: Option<String>,
    pub(crate) domain: Domain,
    pub(crate) completer: Option<CompleterId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Variant {
    Fixed {
        args: Vec<String>,
        about: Option<String>,
    },
    Numbered {
        placeholder: String,
        range: RangeInclusive<u8>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CatalogEntry {
    pub(crate) path: Vec<String>,
    pub(crate) aliases: Vec<Vec<String>>,
    pub(crate) about: String,
    pub(crate) heading: Heading,
    pub(crate) args: Vec<ArgSpec>,
    pub(crate) run: RunKind,
    pub(crate) flag_overrides: Vec<FlagOverride>,
    pub(crate) danger: bool,
    pub(crate) variants: Vec<Variant>,
    pub(crate) omit_bare: bool,
}

impl CatalogEntry {
    pub(crate) fn effective_run(&self, set_arg_ids: &[&str]) -> RunKind {
        self.flag_overrides
            .iter()
            .rfind(|override_rule| set_arg_ids.contains(&override_rule.arg_id))
            .map_or(self.run, |override_rule| override_rule.run)
    }
}

#[derive(Debug)]
pub(crate) struct Catalog {
    entries: Vec<CatalogEntry>,
    by_path: BTreeMap<Vec<String>, usize>,
}

impl Catalog {
    pub(crate) fn entries(&self) -> &[CatalogEntry] {
        &self.entries
    }

    pub(crate) fn excluded(&self) -> &'static [ExcludedCommand] {
        classify::excluded()
    }

    pub(crate) fn lookup<S: AsRef<str>>(&self, path: &[S]) -> Option<&CatalogEntry> {
        let key: Vec<String> = path.iter().map(|part| part.as_ref().to_owned()).collect();
        self.by_path.get(&key).map(|&index| &self.entries[index])
    }
}

pub(crate) fn raw_cli_command() -> &'static clap::Command {
    static RAW_CLI: OnceLock<clap::Command> = OnceLock::new();
    RAW_CLI.get_or_init(|| {
        let mut cmd = Cli::command();
        cmd.build();
        cmd
    })
}

pub(crate) fn catalog() -> &'static Catalog {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    CATALOG.get_or_init(|| todo!("cli::catalog::catalog implemented in Step 2"))
}
