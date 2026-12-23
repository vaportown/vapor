// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The daemon's blocking locks. A release has the standard library's own. A build with debug
//! assertions, which every test uses, also finds what could stop the daemon for good, even when
//! it went well this time: a thread that waits for a lock it holds, and two locks that are taken
//! in both orders. Two readers count as well, because the second one can't pass a writer that
//! waits between them.

#[cfg(not(debug_assertions))]
pub use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
#[cfg(debug_assertions)]
pub use watched::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

#[cfg(debug_assertions)]
mod watched {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};
    use std::fmt;
    use std::ops::{Deref, DerefMut};
    use std::panic::Location;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{self, LockResult, PoisonError, TryLockError, TryLockResult};

    type Place = &'static Location<'static>;
    /// For each lock, those that a thread took while it held this one, and where it did both.
    type Taken = BTreeMap<u64, BTreeMap<u64, (Place, Place)>>;

    pub type MutexGuard<'a, T> = Guard<sync::MutexGuard<'a, T>>;
    pub type RwLockReadGuard<'a, T> = Guard<sync::RwLockReadGuard<'a, T>>;
    pub type RwLockWriteGuard<'a, T> = Guard<sync::RwLockWriteGuard<'a, T>>;

    thread_local! {
        /// The locks that this thread holds, and where it took them.
        static HELD: RefCell<Vec<(u64, Place)>> = const { RefCell::new(Vec::new()) };
    }
    static TAKEN: sync::Mutex<Taken> = sync::Mutex::new(BTreeMap::new());

    /// Tells one lock from another. A lock gets it when it is used first.
    struct Number(AtomicU64);

    impl Number {
        fn get(&self) -> u64 {
            static LAST: AtomicU64 = AtomicU64::new(0);
            let known = self.0.load(Ordering::Relaxed);
            if known != 0 {
                return known;
            }
            let new = LAST.fetch_add(1, Ordering::Relaxed) + 1;
            let first = self
                .0
                .compare_exchange(0, new, Ordering::Relaxed, Ordering::Relaxed);
            first.map_or_else(|other| other, |_| new)
        }
    }

    /// Called before a thread waits for a lock.
    fn ask(lock: u64, here: Place) {
        // What a panic lets go may lock something, and a second panic would hide the first.
        if std::thread::panicking() {
            return;
        }
        let held = HELD.try_with(|held| held.borrow().clone());
        let held = held.unwrap_or_default();
        if let Some((_, there)) = held.iter().find(|(had, _)| *had == lock) {
            panic!("{here} waits for the lock that the same thread took at {there}");
        }
        for (first, there) in held {
            let mut taken = TAKEN.lock().unwrap_or_else(PoisonError::into_inner);
            if taken.get(&first).is_some_and(|had| had.contains_key(&lock)) {
                continue;
            }
            if let Some((one, other)) = taken_under(&taken, lock, first) {
                drop(taken);
                panic!(
                    "{here} waits for a lock while it holds the one from {there}, but {other} \
                     took them the other way round, after {one}"
                );
            }
            taken.entry(first).or_default().insert(lock, (there, here));
        }
    }

    /// Where a thread took `lock` while it held `first`, or a lock that is taken under `first`.
    fn taken_under(taken: &Taken, first: u64, lock: u64) -> Option<(Place, Place)> {
        let (mut open, mut seen) = (vec![first], BTreeSet::from([first]));
        while let Some(at) = open.pop() {
            for (next, places) in taken.get(&at).into_iter().flatten() {
                if *next == lock {
                    return Some(*places);
                }
                if seen.insert(*next) {
                    open.push(*next);
                }
            }
        }
        None
    }

    pub struct Guard<G> {
        guard: G,
        _held: Held,
    }

    struct Held(u64);

    impl Drop for Held {
        fn drop(&mut self) {
            let _ = HELD.try_with(|held| {
                let mut held = held.borrow_mut();
                if let Some(at) = held.iter().rposition(|(lock, _)| *lock == self.0) {
                    held.remove(at);
                }
            });
        }
    }

    impl<G: Deref> Deref for Guard<G> {
        type Target = G::Target;

        fn deref(&self) -> &G::Target {
            &self.guard
        }
    }

    impl<G: DerefMut> DerefMut for Guard<G> {
        fn deref_mut(&mut self) -> &mut G::Target {
            &mut self.guard
        }
    }

    fn guard<G>(result: LockResult<G>, lock: u64, here: Place) -> LockResult<Guard<G>> {
        let _ = HELD.try_with(|held| held.borrow_mut().push((lock, here)));
        let _held = Held(lock);
        match result {
            Ok(guard) => Ok(Guard { guard, _held }),
            Err(poisoned) => {
                let guard = poisoned.into_inner();
                Err(PoisonError::new(Guard { guard, _held }))
            }
        }
    }

    fn try_guard<G>(result: TryLockResult<G>, lock: u64, here: Place) -> TryLockResult<Guard<G>> {
        let result = match result {
            Ok(guard) => Ok(guard),
            Err(TryLockError::Poisoned(poisoned)) => Err(poisoned),
            Err(TryLockError::WouldBlock) => return Err(TryLockError::WouldBlock),
        };
        guard(result, lock, here).map_err(TryLockError::Poisoned)
    }

    macro_rules! lock {
        ($name:ident: $($take:ident, $try_take:ident -> $given:ident;)+) => {
            pub struct $name<T> {
                number: Number,
                lock: sync::$name<T>,
            }

            impl<T> $name<T> {
                pub const fn new(value: T) -> Self {
                    Self {
                        number: Number(AtomicU64::new(0)),
                        lock: sync::$name::new(value),
                    }
                }

                $(
                    #[track_caller]
                    pub fn $take(&self) -> LockResult<$given<'_, T>> {
                        let (number, here) = (self.number.get(), Location::caller());
                        ask(number, here);
                        guard(self.lock.$take(), number, here)
                    }

                    #[track_caller]
                    pub fn $try_take(&self) -> TryLockResult<$given<'_, T>> {
                        try_guard(self.lock.$try_take(), self.number.get(), Location::caller())
                    }
                )+
            }

            impl<T: Default> Default for $name<T> {
                fn default() -> Self {
                    Self::new(T::default())
                }
            }

            impl<T: fmt::Debug> fmt::Debug for $name<T> {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    self.lock.fmt(f)
                }
            }
        };
    }

    lock!(Mutex: lock, try_lock -> MutexGuard;);
    lock!(RwLock: read, try_read -> RwLockReadGuard; write, try_write -> RwLockWriteGuard;);

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::panic::{AssertUnwindSafe, catch_unwind};

        fn stops(work: impl FnOnce()) -> bool {
            catch_unwind(AssertUnwindSafe(work)).is_err()
        }

        #[test]
        fn a_thread_cannot_wait_for_a_lock_that_it_holds() {
            let (one, table) = (Mutex::new(1), RwLock::new(1));
            assert!(stops(|| {
                let _held = one.lock();
                drop(one.lock());
            }));
            // Nobody writes, so this would have gone well.
            assert!(stops(|| {
                let _held = table.read();
                drop(table.read());
            }));
            // Each guard is gone, and so is what the thread remembers of it.
            *table.write().unwrap() = 2;
            assert_eq!(*table.read().unwrap(), 2);
        }

        #[test]
        fn two_locks_have_one_order() {
            let [a, b, c] = [(); 3].map(Mutex::new);
            let under = |first: &Mutex<()>, then: &Mutex<()>| {
                stops(|| {
                    let _first = first.lock();
                    let _then = then.lock();
                })
            };
            assert!(!under(&a, &b) && !under(&b, &c) && !under(&a, &b));
            // Another thread could be halfway through the first ones.
            assert!(under(&b, &a));
            assert!(under(&c, &a), "b is between them");
            for lock in [&c, &b, &a] {
                drop(lock.lock());
            }
        }
    }
}
