//! Explicit unlock ownership, including when another descriptor shares the file.

use std::{fs::File, fs::TryLockError, io};

pub(super) struct FileLockGuard {
    file: File,
    locked: bool,
}

impl FileLockGuard {
    pub(super) fn new(file: File) -> Self {
        Self {
            file,
            locked: false,
        }
    }

    pub(super) fn lock(&mut self) -> io::Result<()> {
        if !self.locked {
            self.file.lock()?;
            self.locked = true;
            #[cfg(all(test, unix))]
            test_support::notify(test_support::LockEvent::Acquired, &self.file);
        }
        Ok(())
    }

    pub(super) fn try_lock(&mut self) -> Result<(), TryLockError> {
        self.file.try_lock()?;
        self.locked = true;
        #[cfg(all(test, unix))]
        test_support::notify(test_support::LockEvent::Acquired, &self.file);
        Ok(())
    }

    pub(super) fn lock_shared(&mut self) -> io::Result<()> {
        self.file.lock_shared()?;
        self.locked = true;
        #[cfg(all(test, unix))]
        test_support::notify(test_support::LockEvent::Acquired, &self.file);
        Ok(())
    }

    pub(super) fn try_lock_shared(&mut self) -> Result<(), TryLockError> {
        self.file.try_lock_shared()?;
        self.locked = true;
        #[cfg(all(test, unix))]
        test_support::notify(test_support::LockEvent::Acquired, &self.file);
        Ok(())
    }

    pub(super) fn unlock(&mut self) -> io::Result<()> {
        if self.locked {
            #[cfg(all(test, unix))]
            test_support::notify(test_support::LockEvent::Releasing, &self.file);
            self.file.unlock()?;
            self.locked = false;
        }
        Ok(())
    }

    #[cfg(all(test, unix))]
    pub(super) fn try_clone(&self) -> io::Result<File> {
        self.file.try_clone()
    }
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = self.unlock();
    }
}

#[cfg(all(test, unix))]
pub(super) mod test_support;
#[cfg(test)]
mod tests;
