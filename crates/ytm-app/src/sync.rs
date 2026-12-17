//! A mutex that remembers who holds it and who waits for it, so a frozen
//! window can be explained in the log: the watchdog in [`crate::log`]
//! writes [`report`] when the UI thread stops answering. Taking a lock the
//! same thread already holds is logged at once with both places.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::sync::{Mutex as StdMutex, MutexGuard as StdGuard, OnceLock, TryLockError};
use std::thread::ThreadId;
use std::time::Instant;

struct Holder {
    thread: ThreadId,
    thread_name: String,
    at: &'static Location<'static>,
    since: Instant,
}

struct Waiter {
    thread_name: String,
    at: &'static Location<'static>,
    lock: &'static Location<'static>,
    since: Instant,
}

#[derive(Default)]
struct Registry {
    held: HashMap<usize, Holder>,
    waiting: HashMap<ThreadId, Waiter>,
}

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    static REGISTRY: OnceLock<StdMutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default).lock().unwrap_or_else(|p| p.into_inner())
}

fn thread_name() -> String {
    let t = std::thread::current();
    t.name().map(str::to_owned).unwrap_or_else(|| format!("{:?}", t.id()))
}

pub struct Mutex<T> {
    inner: StdMutex<T>,
    /// Where the mutex was made, which names it in reports.
    made: &'static Location<'static>,
}

impl<T: Default> Default for Mutex<T> {
    #[track_caller]
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> Mutex<T> {
    #[track_caller]
    pub fn new(value: T) -> Self {
        Self { inner: StdMutex::new(value), made: Location::caller() }
    }

    fn addr(&self) -> usize {
        self as *const Self as usize
    }

    /// Locks, waiting if needed. Never fails (a poisoned lock is taken over);
    /// returns a `Result` so call sites read like the standard mutex.
    #[track_caller]
    pub fn lock(&self) -> Result<MutexGuard<'_, T>, std::convert::Infallible> {
        let at = Location::caller();
        let guard = match self.inner.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => {
                let me = std::thread::current().id();
                {
                    let mut r = registry();
                    if let Some(holder) = r.held.get(&self.addr()).filter(|h| h.thread == me) {
                        crate::log!(
                            "DEADLOCK: {} locks the mutex made at {} again at {}; it already holds it from {}",
                            thread_name(),
                            self.made,
                            at,
                            holder.at
                        );
                    }
                    r.waiting.insert(me, Waiter { thread_name: thread_name(), at, lock: self.made, since: Instant::now() });
                }
                let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                registry().waiting.remove(&me);
                guard
            }
        };
        let holder = Holder { thread: std::thread::current().id(), thread_name: thread_name(), at, since: Instant::now() };
        registry().held.insert(self.addr(), holder);
        Ok(MutexGuard { inner: guard, addr: self.addr() })
    }
}

pub struct MutexGuard<'a, T> {
    inner: StdGuard<'a, T>,
    addr: usize,
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        registry().held.remove(&self.addr);
    }
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.inner
    }
}

/// Who waits for which lock, and who holds the locks, right now.
pub fn report() -> String {
    let r = registry();
    let mut lines = Vec::new();
    for w in r.waiting.values() {
        lines.push(format!("  {} waits {} ms at {} for the mutex made at {}", w.thread_name, w.since.elapsed().as_millis(), w.at, w.lock));
    }
    for h in r.held.values() {
        lines.push(format!("  {} holds since {} ms a mutex it took at {}", h.thread_name, h.since.elapsed().as_millis(), h.at));
    }
    if lines.is_empty() {
        "  no app locks held or awaited".into()
    } else {
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn reports_holders_and_waiters() {
        let m = Arc::new(Mutex::new(1));
        let guard = m.lock().unwrap();
        let other = m.clone();
        let waiter = std::thread::Builder::new()
            .name("waiter".into())
            .spawn(move || {
                *other.lock().unwrap() += 1;
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let text = report();
        assert!(text.contains("waiter waits"), "{text}");
        assert!(text.contains("sync.rs"), "{text}");
        drop(guard);
        waiter.join().unwrap();
        assert_eq!(*m.lock().unwrap(), 2);
        assert!(!report().contains("waiter waits"));
    }
}
