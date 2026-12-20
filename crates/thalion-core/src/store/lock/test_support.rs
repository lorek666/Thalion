//! Thread-local observation of real lock lifetimes without sleeps or unsafe code.

use std::{cell::RefCell, fs::File, io, os::unix::fs::MetadataExt, path::Path, rc::Rc};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockEvent {
    Acquired,
    Releasing,
}

type Callback = Box<dyn FnMut(LockEvent, &File)>;
type Observation = (u64, u64, Callback);

thread_local! {
    static OBSERVER: RefCell<Option<Observation>> = const { RefCell::new(None) };
}

pub(crate) struct Observer;

impl Drop for Observer {
    fn drop(&mut self) {
        OBSERVER.with(|slot| *slot.borrow_mut() = None);
    }
}

pub(crate) fn observe(
    path: &Path,
    callback: impl FnMut(LockEvent, &File) + 'static,
) -> io::Result<Observer> {
    let metadata = std::fs::metadata(path)?;
    OBSERVER.with(|slot| {
        assert!(slot.borrow().is_none(), "only one observer per test thread");
        *slot.borrow_mut() = Some((metadata.dev(), metadata.ino(), Box::new(callback)));
    });
    Ok(Observer)
}

pub(crate) fn notify(event: LockEvent, file: &File) {
    OBSERVER.with(|slot| {
        if let Some((device, inode, callback)) = &mut *slot.borrow_mut() {
            let Ok(metadata) = file.metadata() else {
                return;
            };
            if metadata.dev() == *device && metadata.ino() == *inode {
                callback(event, file);
            }
        }
    });
}

pub(crate) fn capture(path: &Path) -> io::Result<(Observer, Rc<RefCell<Vec<File>>>)> {
    let inherited = Rc::new(RefCell::new(Vec::new()));
    let captured = inherited.clone();
    let observer = observe(path, move |event, file| {
        if event == LockEvent::Acquired
            && let Ok(cloned) = file.try_clone()
        {
            captured.borrow_mut().push(cloned);
        }
    });
    Ok((observer?, inherited))
}

pub(crate) fn assert_unlocked(path: &Path) -> io::Result<()> {
    let contender = crate::store::open_lock_file(path)?;
    match contender.try_lock() {
        Ok(()) => contender.unlock(),
        Err(std::fs::TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "lock remains busy despite explicit unlock",
        )),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}
