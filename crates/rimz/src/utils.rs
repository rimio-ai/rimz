//! Small cross-domain helpers, grouped into cohesive submodules.

pub mod env;
pub mod filter;
pub mod parallel;
pub mod path;
pub mod size;
pub mod suggest;
pub mod time;
pub mod tokens;

/// An error's messages outermost first, each trimmed, without any source the
/// message kept before it already contains.
pub fn distinct_error_messages(error: &anyhow::Error) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for cause in error.chain() {
        let message = cause.to_string();
        let message = message.trim();
        if kept.last().is_some_and(|last| last.contains(message)) {
            continue;
        }
        kept.push(message.to_owned());
    }
    kept
}
