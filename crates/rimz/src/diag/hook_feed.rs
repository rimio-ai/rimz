//! Machine-level hook feed failures, including failures before room resolution.

use serde::Serialize;

pub fn append(source: &str, event: Option<&str>, error: &str) {
    #[derive(Serialize)]
    struct Record<'a> {
        at: jiff::Timestamp,
        source: &'a str,
        event: Option<&'a str>,
        error: &'a str,
    }
    crate::disk::rotating::append(
        &crate::disk::paths::logs_dir().join("hook-feed.log.jsonl"),
        4 * 1024 * 1024,
        &Record {
            at: jiff::Timestamp::now(),
            source,
            event,
            error,
        },
    );
}
