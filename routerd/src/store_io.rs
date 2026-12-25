//! Store I/O that a process can give up waiting for.
//!
//! An `fsync` or a read on storage that hangs does not return, and no signal ends it. The
//! guard therefore does no store I/O in the thread that decides. One other thread does all
//! of it, one operation after another. If that thread does not answer in time, the
//! operation counts as [`StoreFault::Hung`] and stays where it is.
//!
//! There is never a second operation behind one that hangs. So whatever still reaches the
//! disk later is the one write the caller knows about.

use std::cell::RefCell;
use std::io;
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use routerd_engine::host::StoreFault;

use crate::files::Directory;
use crate::state::fault;

/// The files of a store by name, each write durable when it returns.
pub trait StoreFiles: Send {
    /// Content of a file, `None` if there is none. What it returns is durable.
    fn read(&self, name: &str) -> io::Result<Option<String>>;
    fn replace(&self, name: &str, content: &[u8]) -> io::Result<()>;
    fn append(&self, name: &str, text: &[u8]) -> io::Result<()>;
    fn remove(&self, name: &str) -> io::Result<()>;
    fn names(&self) -> io::Result<Vec<String>>;
}

impl StoreFiles for Directory {
    fn read(&self, name: &str) -> io::Result<Option<String>> {
        Directory::read(self, name)
    }

    fn replace(&self, name: &str, content: &[u8]) -> io::Result<()> {
        Directory::replace(self, name, content)
    }

    fn append(&self, name: &str, text: &[u8]) -> io::Result<()> {
        Directory::append(self, name, text)
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        Directory::remove(self, name)
    }

    fn names(&self) -> io::Result<Vec<String>> {
        Directory::names(self)
    }
}

/// Opens the store. This can hang like everything else, so it happens in the thread too.
/// It is called again after an error.
pub type OpenStore = Box<dyn Fn() -> io::Result<Box<dyn StoreFiles>> + Send>;

/// How long to wait for the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Patience {
    /// For one operation.
    pub operation: Duration,
    /// For all operations since the last [`Budget::renew`].
    pub total: Duration,
}

/// The time that is left for store I/O. Clones share it.
#[derive(Debug, Clone)]
pub struct Budget {
    patience: Patience,
    until: Arc<Mutex<Instant>>,
}

impl Budget {
    pub fn new(patience: Patience) -> Self {
        Self {
            patience,
            until: Arc::new(Mutex::new(Instant::now() + patience.total)),
        }
    }

    /// Start again. The guard does this before every look at the store.
    pub fn renew(&self) {
        let until = Instant::now() + self.patience.total;
        *self.until.lock().unwrap_or_else(PoisonError::into_inner) = until;
    }

    /// Allow `total` from now on, if that is longer than what is left.
    pub fn extend(&self, total: Duration) {
        let mut until = self.until.lock().unwrap_or_else(PoisonError::into_inner);
        *until = (*until).max(Instant::now() + total);
    }

    fn left(&self) -> Duration {
        let until = *self.until.lock().unwrap_or_else(PoisonError::into_inner);
        until
            .saturating_duration_since(Instant::now())
            .min(self.patience.operation)
    }
}

type Job = Box<dyn FnOnce(io::Result<&dyn StoreFiles>) + Send>;

/// The thread that does the I/O.
pub struct StoreIo {
    jobs: Sender<Job>,
    budget: Budget,
    /// Closed as soon as the operation that hung has ended.
    unfinished: RefCell<Option<Receiver<()>>>,
}

impl StoreIo {
    pub fn start(open: OpenStore, budget: Budget) -> io::Result<Self> {
        let (jobs, received) = channel::<Job>();
        thread::Builder::new()
            .name("store-io".to_owned())
            .spawn(move || {
                let mut files = None;
                for job in received {
                    if files.is_none() {
                        match open() {
                            Ok(opened) => files = Some(opened),
                            Err(error) => {
                                job(Err(error));
                                continue;
                            }
                        }
                    }
                    if let Some(files) = &files {
                        job(Ok(files.as_ref()));
                    }
                }
            })?;
        Ok(Self {
            jobs,
            budget,
            unfinished: RefCell::new(None),
        })
    }

    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    /// Whether an operation that was given up is still running.
    pub fn is_hung(&self) -> bool {
        let mut unfinished = self.unfinished.borrow_mut();
        let hung = unfinished
            .as_ref()
            .is_some_and(|running| running.try_recv() == Err(TryRecvError::Empty));
        if !hung {
            *unfinished = None;
        }
        hung
    }

    /// Do one operation. `Hung` if it takes too long, or at once if an earlier one still
    /// runs.
    pub fn call<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&dyn StoreFiles) -> io::Result<T> + Send + 'static,
    ) -> Result<T, StoreFault> {
        if self.is_hung() {
            return Err(StoreFault::Hung);
        }
        // Nobody would wait for it, and a write would still change the store.
        let left = self.budget.left();
        if left.is_zero() {
            return Err(StoreFault::Hung);
        }
        let (answer, answered) = channel();
        let (running, ended) = channel::<()>();
        let job: Job = Box::new(move |files| {
            // Dropped last, after everything that the operation owns.
            let _running = running;
            let _ = answer.send(files.and_then(operation));
        });
        // Without the thread nothing answers any more.
        self.jobs.send(job).map_err(|_| StoreFault::Hung)?;
        match answered.recv_timeout(left) {
            Ok(result) => result.map_err(fault),
            Err(_) => {
                *self.unfinished.borrow_mut() = Some(ended);
                Err(StoreFault::Hung)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast_directory::fast_directory;

    const SHORT: Patience = Patience {
        operation: Duration::from_secs(1),
        total: Duration::from_millis(1600),
    };

    fn start(place: &tempfile::TempDir) -> (StoreIo, Budget) {
        let path = place.path().to_owned();
        let budget = Budget::new(SHORT);
        let open: OpenStore = Box::new(move || Ok(Box::new(Directory::open(&path)?)));
        (StoreIo::start(open, budget.clone()).unwrap(), budget)
    }

    #[test]
    fn an_operation_that_hangs_is_given_up_and_nothing_queues_behind_it() {
        let place = fast_directory();
        let (io, budget) = start(&place);
        budget.renew();
        io.call(|files| files.replace("file", b"old")).unwrap();

        let (release, held) = channel::<()>();
        let begin = Instant::now();
        let hung = io.call(move |files| {
            let _ = held.recv();
            files.replace("file", b"late")
        });
        assert_eq!(hung, Err(StoreFault::Hung));
        assert!(begin.elapsed() >= SHORT.operation);
        budget.renew();
        for _ in 0..100 {
            let refused = io.call(|files| files.replace("file", b"never"));
            assert_eq!(refused, Err(StoreFault::Hung));
        }
        assert!(io.is_hung());

        // The write that was under way still lands, and then the store works again.
        release.send(()).unwrap();
        while io.is_hung() {
            thread::sleep(Duration::from_millis(1));
        }
        budget.renew();
        assert_eq!(io.call(|files| files.read("file")), Ok(Some("late".into())));
    }

    #[test]
    fn slow_operations_together_do_not_take_longer_than_the_budget() {
        let place = fast_directory();
        let (io, budget) = start(&place);
        budget.renew();
        let begin = Instant::now();
        let slow = |_: &dyn StoreFiles| {
            thread::sleep(Duration::from_millis(600));
            Ok(())
        };
        let done = (0..100).take_while(|_| io.call(slow).is_ok()).count();
        assert!(done < 3, "{done}");
        // Only the last one was given up, and it had at most what was left.
        assert!(begin.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn an_operation_without_time_left_does_not_start() {
        let place = fast_directory();
        let (io, budget) = start(&place);
        budget.renew();
        thread::sleep(SHORT.total);
        let refused = io.call(|files| files.replace("file", b"never"));
        assert_eq!(refused, Err(StoreFault::Hung));
        assert!(!io.is_hung());
        budget.renew();
        assert_eq!(io.call(|files| files.read("file")), Ok(None));
    }

    #[test]
    fn a_store_that_cannot_be_opened_is_tried_again() {
        let place = fast_directory();
        let path = place.path().join("store");
        let open = {
            let path = path.clone();
            move || Ok(Box::new(Directory::open(&path)?) as Box<dyn StoreFiles>)
        };
        let budget = Budget::new(Patience {
            operation: Duration::from_secs(10),
            total: Duration::from_secs(10),
        });
        let io = StoreIo::start(Box::new(open), budget).unwrap();
        assert_eq!(
            io.call(|files| files.read("head")),
            Err(StoreFault::ReadOnly)
        );
        std::fs::create_dir(&path).unwrap();
        assert_eq!(io.call(|files| files.read("head")), Ok(None));
    }
}
