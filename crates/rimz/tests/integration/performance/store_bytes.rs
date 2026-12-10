//! Event-log byte ceiling for one lifecycle event with no enrichment.

use rimz::store::event_log;
use rimz::testkit::bytes_written;

use crate::common::Harness;

const BARE_EVENT_BYTES_CEILING: u64 = 1024;

#[test]
fn bare_lifecycle_event_writes_under_one_kib() {
    let h = Harness::new();
    let paths = h.store.paths();
    let event = crate::common::lifecycle_event(&h, "rimz-perf", "SessionStart", "agent-0");

    let before = bytes_written();
    event_log::append(&paths.events_log, &event).expect("append lifecycle event");
    let written = bytes_written() - before;

    assert!(written > 0, "the append was counted");
    assert!(
        written <= BARE_EVENT_BYTES_CEILING,
        "one lifecycle event wrote {written} bytes, above the \
         {BARE_EVENT_BYTES_CEILING}-byte durable-write budget"
    );
}
