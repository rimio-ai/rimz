use std::path::PathBuf;
use std::time::Instant;

use serde::Serialize;
use serde_json::{Map, Value};

use super::catalog::Call;

pub trait Runner: Send + Sync {
    fn run(
        &self,
        tool: &str,
        raw_arguments: Value,
        call: Call,
        cancelled: &dyn Fn() -> bool,
    ) -> Answer;

    fn poll_build(&self, _now: Instant) -> Option<PathBuf> {
        None
    }

    fn next_build_poll(&self) -> Option<Instant> {
        None
    }

    fn recheck_build(&self) -> Option<PathBuf> {
        None
    }
}

#[derive(Debug, PartialEq)]
pub enum Answer {
    Data(Map<String, Value>),
    Text(String),
    Failure(Failure),
}

impl Answer {
    pub fn data(value: &impl Serialize) -> Self {
        match serde_json::to_value(value) {
            Ok(Value::Object(map)) => Self::Data(map),
            Ok(other) => Self::Failure(Failure::new(format!(
                "the answer is not a JSON object: {other}"
            ))),
            Err(err) => Self::Failure(Failure::new(format!("encoding the answer: {err}"))),
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Failure {
    pub error: String,
    pub hint: Option<String>,
    pub extra: Map<String, Value>,
}

impl Failure {
    pub fn new(error: impl Into<String>) -> Self {
        Self {
            error: error.into(),
            hint: None,
            extra: Map::new(),
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn append_hint(mut self, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        self.hint = Some(match self.hint {
            Some(existing) => format!("{existing}; {hint}"),
            None => hint,
        });
        self
    }

    pub(super) fn into_value(self) -> Value {
        let mut map = Map::new();
        map.insert("error".to_owned(), Value::String(self.error));
        if let Some(hint) = self.hint {
            map.insert("hint".to_owned(), Value::String(hint));
        }
        map.extend(
            self.extra
                .into_iter()
                .filter(|(key, _)| key != "error" && key != "hint"),
        );
        Value::Object(map)
    }
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self::new(crate::utils::distinct_error_messages(&error).join(": "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, thiserror::Error)]
    #[error("listed skill 'issue' is marked user-only")]
    struct Inner;

    #[derive(Debug, thiserror::Error)]
    #[error("profile 'host' cannot launch: {0}")]
    struct Outer(#[source] Inner);

    #[test]
    fn failure_from_anyhow_does_not_repeat_embedded_source() {
        let failure = Failure::from(anyhow::Error::new(Outer(Inner)));
        assert_eq!(
            failure.error,
            "profile 'host' cannot launch: listed skill 'issue' is marked user-only"
        );
    }

    #[test]
    fn append_hint_sets_absent_hint_and_joins_onto_existing() {
        let absent = Failure::new("bad").append_hint("try later");
        let existing = Failure::new("bad")
            .with_hint("pass an id")
            .append_hint("try later");
        assert_eq!(
            (absent.hint.as_deref(), existing.hint.as_deref()),
            (Some("try later"), Some("pass an id; try later"))
        );
    }

    #[test]
    fn failure_extra_cannot_overwrite_error_or_hint() {
        let mut with_hint = Failure::new("outer").with_hint("keep me");
        with_hint
            .extra
            .insert("error".to_owned(), serde_json::json!("clobbered"));
        with_hint
            .extra
            .insert("hint".to_owned(), serde_json::json!("clobbered"));
        with_hint
            .extra
            .insert("warnings".to_owned(), serde_json::json!(["kept"]));
        assert_eq!(
            with_hint.into_value(),
            serde_json::json!({
                "error": "outer",
                "hint": "keep me",
                "warnings": ["kept"],
            })
        );

        let mut without_hint = Failure::new("outer");
        without_hint
            .extra
            .insert("hint".to_owned(), serde_json::json!("injected"));
        assert_eq!(
            without_hint.into_value(),
            serde_json::json!({ "error": "outer" })
        );
    }
}
