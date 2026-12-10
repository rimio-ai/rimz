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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_error_messages_drops_a_source_its_context_already_quotes() {
        let duplicated = anyhow::anyhow!("  io: denied  ").context("  read x: io: denied  ");
        assert_eq!(
            distinct_error_messages(&duplicated),
            vec!["read x: io: denied"]
        );

        let separate = anyhow::anyhow!("  disk full  ").context("  save failed  ");
        assert_eq!(
            distinct_error_messages(&separate),
            vec!["save failed", "disk full"]
        );
    }
}
