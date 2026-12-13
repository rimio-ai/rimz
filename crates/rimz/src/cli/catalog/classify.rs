#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TerminalAfter {
    Return,
    CloseOnSuccess,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RunKind {
    Act,
    Output,
    Stream,
    Terminal { after: TerminalAfter },
    OpenNew,
    OpenKeys,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FlagOverride {
    pub(crate) arg_id: &'static str,
    pub(crate) long: &'static str,
    pub(crate) run: RunKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ExcludedCommand {
    pub(crate) path: &'static [&'static str],
    pub(crate) reason: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum LeafClass {
    Admitted {
        run: RunKind,
        flag_overrides: &'static [FlagOverride],
        danger: bool,
    },
    NotHere(&'static str),
}

pub(crate) fn classify(_path: &[&str]) -> Option<LeafClass> {
    todo!("cli::catalog::classify::classify implemented in Step 2")
}

pub(crate) fn excluded() -> &'static [ExcludedCommand] {
    todo!("cli::catalog::classify::excluded implemented in Step 2")
}
