//! Reading the host in a thread of its own, so that the loop never waits for it.

use std::future::pending;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use routerd_linux::Reading;
use tokio::sync::oneshot;
use tokio::time::{timeout_at, Instant};

/// Reads the host. It blocks, and it should not need more than the time it gets.
pub type HostReader = Arc<dyn Fn(Duration) -> Reading + Send + Sync>;

/// Time for one reading, whatever it consists of.
pub const BUDGET: Duration = Duration::from_secs(3);
/// Longest wait for a reading. It has room for an older one that still runs, and it is
/// shorter than a step of the handshake.
pub const PATIENCE: Duration = Duration::from_secs(8);

/// At most one thread that reads the host.
pub struct Worker {
    read: HostReader,
    /// The thread. A dropped sender means that it is gone.
    running: Option<oneshot::Receiver<Reading>>,
    /// Whether the thread has started after the last [`want`](Self::want).
    is_new: bool,
    wanted_by: Option<Instant>,
}

impl Worker {
    pub fn new(read: HostReader) -> Self {
        Self {
            read,
            running: None,
            is_new: false,
            wanted_by: None,
        }
    }

    /// Ask for the state of the host from now on. A reading that runs already is not used.
    pub fn want(&mut self) {
        self.wanted_by = Some(Instant::now() + PATIENCE);
        self.is_new = false;
    }

    /// Nobody needs the result any more.
    pub fn forget(&mut self) {
        self.wanted_by = None;
    }

    /// The reading that was asked for, or `None` if the host does not answer in
    /// [`PATIENCE`]. Waits for ever if nothing is wanted. Cancel safe.
    ///
    /// A thread that hangs is left alone, and there is no second one before it has ended.
    pub async fn next(&mut self) -> Option<Reading> {
        let Some(by) = self.wanted_by else {
            return pending().await;
        };
        loop {
            let running = match &mut self.running {
                Some(running) => running,
                empty => {
                    self.is_new = true;
                    empty.insert(start(Arc::clone(&self.read)))
                }
            };
            let Ok(answer) = timeout_at(by, running).await else {
                self.wanted_by = None;
                return None;
            };
            self.running = None;
            if self.is_new {
                self.wanted_by = None;
                return answer.ok();
            }
        }
    }
}

/// Not a blocking task of the runtime, because the end of the process would wait for it.
fn start(read: HostReader) -> oneshot::Receiver<Reading> {
    let (sender, receiver) = oneshot::channel();
    // Without a thread the sender is dropped, which the receiver notices.
    let _ = thread::Builder::new()
        .name("host-reader".to_owned())
        .spawn(move || {
            let _ = sender.send(read(BUDGET));
        });
    receiver
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::sync::Mutex;

    use tokio::time::timeout;

    use super::*;

    const SHORT: Duration = Duration::from_millis(50);

    /// A reader that ends when the test says so, and the number of its calls.
    fn held() -> (HostReader, mpsc::Sender<()>, Arc<AtomicUsize>) {
        let (release, held) = mpsc::channel();
        let held = Mutex::new(held);
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let read = move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = held.lock().unwrap().recv();
            Reading::host(Duration::ZERO)
        };
        (Arc::new(read), release, calls)
    }

    #[tokio::test]
    async fn an_older_reading_is_not_used_and_there_is_one_thread() {
        let (read, release, calls) = held();
        let mut worker = Worker::new(read);
        assert!(timeout(SHORT, worker.next()).await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0, "nothing was wanted");

        for _ in 0..3 {
            worker.want();
            assert!(timeout(SHORT, worker.next()).await.is_err());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        release.send(()).unwrap();
        release.send(()).unwrap();
        assert!(worker.next().await.is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        worker.want();
        worker.forget();
        assert!(timeout(SHORT, worker.next()).await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_reader_that_panics_is_no_answer() {
        let mut worker = Worker::new(Arc::new(|_| panic!("on purpose")));
        for _ in 0..2 {
            worker.want();
            assert!(worker.next().await.is_none());
        }
    }
}
