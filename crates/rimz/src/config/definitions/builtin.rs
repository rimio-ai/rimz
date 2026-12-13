//! The harness bases RimZ ships, one Markdown file per provider in `builtin/`, compiled in. A
//! kind that takes a system prompt and has no home or pack base takes its own file, or, without
//! one, the body of `claude.md`; a kind whose prompt appends to the provider's own takes an
//! empty body. None lists tools or capabilities, so a launch on one keeps the provider's own
//! tools. Each loads through the checks a home base passes
//! (`super::BaseLoad::rows`) and reaches a launch only under a definition
//! (`super::DefinitionSource::built_in_base`), never as a profile row.

use std::borrow::Cow;

use crate::agents::AgentDefinition;
use crate::config::PromptSource;

const CLAUDE: &str = include_str!("builtin/claude.md");
const FILES: [(&str, &str); 5] = [
    ("antigravity", include_str!("builtin/antigravity.md")),
    ("claude", CLAUDE),
    ("codex", include_str!("builtin/codex.md")),
    ("opencode", include_str!("builtin/opencode.md")),
    ("pi", include_str!("builtin/pi.md")),
];

pub(super) fn text(definition: &AgentDefinition) -> Option<Cow<'static, str>> {
    if !definition.spec().launch.takes_system_prompt() {
        return None;
    }
    let kind = definition.spec().kind;
    if let Some((_, text)) = FILES.iter().find(|(name, _)| *name == kind) {
        return Some(Cow::Borrowed(text));
    }
    let body = if crate::agents::system_prompt_appends(kind) {
        ""
    } else {
        // The embedded files parse, as the suite's test over every built-in base proves.
        super::frontmatter::split(&PromptSource::built_in_origin("claude"), CLAUDE)
            .map_or("", |(_, body)| body)
    };
    Some(Cow::Owned(format!(
        "---\ndescription: The built-in harness base for {kind}.\n---\n{body}"
    )))
}
