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
        super::frontmatter::split(&PromptSource::built_in_origin("claude"), CLAUDE)
            .map_or("", |(_, body)| body)
    };
    Some(Cow::Owned(format!(
        "---\ndescription: The built-in harness base for {kind}.\n---\n{body}"
    )))
}
