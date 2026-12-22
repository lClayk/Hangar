//! Work spread over a few threads for as long as it takes: reading many small files is mostly
//! waiting, on the disk and on the virus scanner that looks into each, and both take several at once.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// The most threads at once. More gain nothing: 8 read 6,500 scripts six times as fast as one, and
/// so do 16.
const THREADS: usize = 8;
/// Fewer jobs than this take less time than starting threads.
const WORTH: usize = 8;

/// Runs `work` on each of `jobs`, and on each job it adds, in no set order; answers what it gave. A
/// job that panics gives nothing.
pub(crate) fn spread<J: Send, R: Send>(mut jobs: Vec<J>, work: impl Fn(J, &mut Vec<J>) -> Option<R> + Sync) -> Vec<R> {
    struct Queue<J> {
        jobs: Vec<J>,
        /// Threads at work on a job, which may add more.
        busy: usize,
    }
    fn lock<J>(queue: &Mutex<Queue<J>>) -> MutexGuard<'_, Queue<J>> {
        queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    let mut done = Vec::new();
    while jobs.len() < WORTH {
        let Some(job) = jobs.pop() else { return done };
        done.extend(work(job, &mut jobs));
    }
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(THREADS);
    let queue = Mutex::new(Queue { jobs, busy: 0 });
    let changed = Condvar::new();
    let run = || {
        let mut done = Vec::new();
        let mut held = lock(&queue);
        loop {
            let Some(job) = held.jobs.pop() else {
                if held.busy == 0 {
                    return done;
                }
                held = changed.wait(held).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            held.busy += 1;
            drop(held);
            let mut more = Vec::new();
            // Caught, so the others never wait for a thread that is gone.
            done.extend(catch_unwind(AssertUnwindSafe(|| work(job, &mut more))).ok().flatten());
            held = lock(&queue);
            held.busy -= 1;
            held.jobs.append(&mut more);
            changed.notify_all();
        }
    };
    std::thread::scope(|scope| {
        let helpers: Vec<_> = (1..threads).map(|_| scope.spawn(run)).collect();
        done.extend(run());
        for helper in helpers {
            done.extend(helper.join().unwrap_or_default());
        }
    });
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_job_and_each_it_adds_runs_once_even_past_one_that_panics() {
        for start in [1, 40] {
            // Each job below 1000 adds two more.
            let jobs: Vec<u32> = (0..start).collect();
            let mut done = spread(jobs, |job, more| {
                if job < 1000 {
                    more.extend([job * 100 + 1000, job * 100 + 1001]);
                }
                Some(job)
            });
            done.sort();
            let mut all: Vec<u32> = (0..start).flat_map(|job| [job, job * 100 + 1000, job * 100 + 1001]).collect();
            all.sort();
            assert_eq!(done, all);
        }
        let done = spread((0..40).collect(), |job: u32, _| {
            assert_ne!(job, 7, "a bad file");
            Some(job)
        });
        assert_eq!(done.len(), 39);
    }
}
