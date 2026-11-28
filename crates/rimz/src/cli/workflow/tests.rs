use jiff::Timestamp;

use super::listed_order;

#[test]
fn a_run_waiting_on_the_user_lists_first_then_the_newest() {
    let at = |second: i64| Timestamp::from_second(second).unwrap();
    let mut runs = [
        ("old", false, at(1)),
        ("asking", true, at(2)),
        ("new", false, at(3)),
    ];
    runs.sort_by_key(|(_, waits, created_at)| listed_order(*waits, *created_at));
    let names: Vec<&str> = runs.iter().map(|(name, ..)| *name).collect();
    assert_eq!(names, ["asking", "new", "old"]);
}
