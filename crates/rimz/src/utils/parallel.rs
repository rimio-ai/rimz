use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

pub use crate::lane::WorkLane;

pub fn bounded_map<T: Sync, R: Send>(
    work_lane: WorkLane,
    max_workers: usize,
    items: &[T],
    map: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    if items.is_empty() {
        return Vec::new();
    }
    let next = AtomicUsize::new(0);
    let results = Mutex::new((0..items.len()).map(|_| None).collect::<Vec<_>>());
    let frame = crate::utils::env::current_frame();
    std::thread::scope(|scope| {
        let next = &next;
        let results = &results;
        let map = &map;
        let workers = max_workers.max(1).min(items.len());
        let handles = (0..workers)
            .map(|_| {
                let frame = frame.clone();
                scope.spawn(move || {
                    crate::lane::set(work_lane);
                    crate::utils::env::with_scope(frame, || {
                        loop {
                            let index = next.fetch_add(1, Ordering::Relaxed);
                            let Some(item) = items.get(index) else {
                                break;
                            };
                            let result = map(item);
                            results
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)[index] =
                                Some(result);
                        }
                    });
                })
            })
            .collect::<Vec<_>>();
        for handle in handles {
            let _ = handle.join();
        }
    });
    results
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .into_iter()
        .flatten()
        .collect()
}
