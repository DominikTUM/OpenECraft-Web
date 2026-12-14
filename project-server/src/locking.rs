//! How long requests wait for the lock of the server and hold it, per place in the code
//! that takes it (`routes.rs:<line>` of the handler): counted always, logged at `debug`,
//! and as a warning when one of them exceeds [`SLOW`]. The baseline before the lock is
//! split (`saas/LOCKING.md`, step 0).

use std::collections::BTreeMap;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Waiting for or holding the lock longer than this is logged as a warning.
pub const SLOW: Duration = Duration::from_millis(100);

/// The times of one place.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Times {
    pub count: u64,
    pub waited: Duration,
    pub waited_max: Duration,
    pub held: Duration,
    pub held_max: Duration,
}

static TIMES: Mutex<BTreeMap<(&'static str, u32), Times>> = Mutex::new(BTreeMap::new());

/// The lock of a value, timed until it is dropped.
pub struct Timed<'a, T> {
    guard: MutexGuard<'a, T>,
    at: &'static Location<'static>,
    waited: Duration,
    since: Instant,
}

/// Locks `mutex` (also when an earlier holder panicked) for the caller's place.
#[track_caller]
pub fn lock<T>(mutex: &Mutex<T>) -> Timed<'_, T> {
    let at = Location::caller();
    let asked = Instant::now();
    let guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let since = Instant::now();
    Timed { guard, at, waited: since - asked, since }
}

impl<T> Deref for Timed<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for Timed<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

impl<T> Drop for Timed<'_, T> {
    fn drop(&mut self) {
        record(self.at.file(), self.at.line(), self.waited, self.since.elapsed());
    }
}

fn record(file: &'static str, line: u32, waited: Duration, held: Duration) {
    let place = format!("{}:{line}", file.rsplit(['/', '\\']).next().unwrap_or(file));
    if waited > SLOW || held > SLOW {
        log::warn!("server lock at {place}: waited {} ms, held {} ms", waited.as_millis(), held.as_millis());
    } else {
        log::debug!("server lock at {place}: waited {} µs, held {} µs", waited.as_micros(), held.as_micros());
    }
    let mut times = TIMES.lock().unwrap_or_else(|e| e.into_inner());
    let t = times.entry((file, line)).or_default();
    t.count += 1;
    t.waited += waited;
    t.waited_max = t.waited_max.max(waited);
    t.held += held;
    t.held_max = t.held_max.max(held);
}

/// The times so far, by place (`file:line`).
#[cfg(test)]
pub fn times() -> Vec<(String, Times)> {
    let times = TIMES.lock().unwrap_or_else(|e| e.into_inner());
    times.iter().map(|((file, line), t)| (format!("{}:{line}", file.rsplit(['/', '\\']).next().unwrap_or(file)), *t)).collect()
}

/// Forgets the times so far.
#[cfg(test)]
pub fn reset() {
    TIMES.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[cfg(test)]
mod tests;
