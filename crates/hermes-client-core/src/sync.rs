//! Locks that keep working after a thread panicked while holding them. The data behind them is
//! still consistent (each change is complete before its guard is dropped), and one crashed task
//! must not take the whole client down with it.

use std::sync::{Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// [`Mutex::lock`] that ignores poisoning.
pub(crate) trait LockAny<T: ?Sized> {
    fn lock_any(&self) -> MutexGuard<'_, T>;
}

impl<T: ?Sized> LockAny<T> for Mutex<T> {
    fn lock_any(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// [`RwLock::read`] and [`RwLock::write`] that ignore poisoning.
pub(crate) trait RwLockAny<T: ?Sized> {
    fn read_any(&self) -> RwLockReadGuard<'_, T>;
    fn write_any(&self) -> RwLockWriteGuard<'_, T>;
}

impl<T: ?Sized> RwLockAny<T> for RwLock<T> {
    fn read_any(&self) -> RwLockReadGuard<'_, T> {
        self.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write_any(&self) -> RwLockWriteGuard<'_, T> {
        self.write().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poisoned_lock_still_opens() {
        let lock = std::sync::Arc::new(Mutex::new(1));
        let poisoner = lock.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.lock().unwrap();
            panic!("poison it");
        })
        .join();
        assert!(lock.is_poisoned());
        *lock.lock_any() += 1;
        assert_eq!(*lock.lock_any(), 2);
        let rw = RwLock::new(5);
        *rw.write_any() += 1;
        assert_eq!(*rw.read_any(), 6);
    }
}
