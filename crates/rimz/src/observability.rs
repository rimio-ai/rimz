pub(crate) const BREADCRUMB_TARGET: &str = "rimz::trail";

pub(crate) const SIDEBAR_HEALTH_TARGET: &str = "rimz::sidebar::health";

pub struct ScopeFacts<'a> {
    pub command: &'a str,
    pub session: Option<&'a str>,
    pub agent: Option<&'a str>,
}

mod repeats;
pub use repeats::RepeatSuppression;

#[cfg(feature = "sentry")]
mod reporting;
#[cfg(feature = "sentry")]
pub use reporting::{Reporting, init, sentry_tracing_layer, set_command_scope};

#[cfg(not(feature = "sentry"))]
mod disabled;
#[cfg(not(feature = "sentry"))]
pub use disabled::{Reporting, init, sentry_tracing_layer, set_command_scope};
