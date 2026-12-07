//! Shared `rustfmt` configuration and unstable-option guard for every xtask
//! formatting path (`fmt`, `fmt --fix`, `fmt --staged`, `lint`, `checks`,
//! `gate`).

/// Unstable rustfmt options passed on the CLI rather than in `rustfmt.toml`.
/// Stable rustfmt ignores unstable keys in `rustfmt.toml` with a warning,
/// while applying them when passed via `--config`.
pub(crate) const CONFIG: &str = "wrap_comments=true,comment_width=100";

/// Substring rustfmt prints to stderr when it rejects an unstable option and
/// skips comment wrapping while still exiting 0.
const UNSTABLE_WARNING_MARKER: &str = "unstable features are only available in nightly channel";

/// Arguments for `cargo fmt --all` in check mode (`--check`).
pub(crate) const CARGO_FMT_CHECK_ARGS: &[&str] =
    &["fmt", "--all", "--", "--check", "--config", CONFIG];

/// Arguments for `cargo fmt --all` in fix mode.
pub(crate) const CARGO_FMT_FIX_ARGS: &[&str] = &["fmt", "--all", "--", "--config", CONFIG];

/// Arguments for bare `rustfmt` on stdin (used by `cargo xtask fmt --staged`).
pub(crate) const STDIN_RUSTFMT_ARGS: &[&str] = &["--emit", "stdout", "--config", CONFIG];

/// Returns an error detail when rustfmt's stderr reports that an unstable
/// option was ignored. If a future toolchain stops honoring `--config` for
/// unstable options on stable, rustfmt would warn and exit 0 without wrapping
/// comments; every xtask fmt path rejects that output so comment wrapping
/// cannot silently turn off.
pub(crate) fn unstable_warning_error(stderr: &str) -> Option<String> {
    let warnings: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains(UNSTABLE_WARNING_MARKER))
        .map(str::trim)
        .collect();
    if warnings.is_empty() {
        return None;
    }
    Some(format!(
        "rustfmt ignored unstable formatting options ({CONFIG}):\n{}\n\
         Comment wrapping did not run; update xtask's rustfmt invocation or toolchain.",
        warnings.join("\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_fmt_invocation_passes_the_shared_config() {
        for args in [CARGO_FMT_CHECK_ARGS, CARGO_FMT_FIX_ARGS, STDIN_RUSTFMT_ARGS] {
            assert!(
                args.windows(2).any(|pair| pair == ["--config", CONFIG]),
                "{args:?}"
            );
        }
        assert!(CARGO_FMT_CHECK_ARGS.contains(&"--check"));
        assert!(!CARGO_FMT_FIX_ARGS.contains(&"--check"));
    }

    #[test]
    fn unstable_warning_error_flags_stable_channel_warning() {
        let stderr = "\
Warning: can't set `wrap_comments = true`, unstable features are only available in nightly channel.
Warning: can't set `comment_width = 100`, unstable features are only available in nightly channel.
";
        let err = unstable_warning_error(stderr).expect("warning must fail");
        assert!(err.contains(CONFIG), "{err}");
        assert!(err.contains("wrap_comments = true"), "{err}");
        assert!(err.contains("comment_width = 100"), "{err}");
        assert!(err.contains("Comment wrapping did not run"), "{err}");
    }

    #[test]
    fn unstable_warning_error_ignores_clean_or_unrelated_stderr() {
        assert_eq!(unstable_warning_error(""), None);
        assert_eq!(
            unstable_warning_error("error: expected one of `!` or `::`, found `<eof>`\n"),
            None
        );
    }
}
