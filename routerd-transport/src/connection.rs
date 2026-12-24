//! Bytes of one authenticated connection.

use std::io;
use std::time::Duration;

use tokio::io::Interest;
use tokio::net::UnixStream;
use tokio::time::{sleep_until, timeout_at, Instant};

use crate::policy::UnixPeer;

/// Time that a peer has to read one whole frame.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

const READ_BYTES: usize = 16 * 1024;

/// What [`Connection::exchange`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    Received(Vec<u8>),
    /// The frame is written. There is room for the next one.
    Written,
    /// It is `until`.
    Idle,
    /// The peer sends nothing more.
    EndOfStream,
    /// The peer did not read the frame in [`WRITE_TIMEOUT`]. The connection is of no use
    /// any more, because the peer may have a part of the frame.
    Stalled,
}

/// A stream whose peer was authenticated.
///
/// It holds at most one frame that is not written yet. What waits behind it stays with the
/// session, which can still replace or drop it.
#[derive(Debug)]
pub struct Connection {
    stream: UnixStream,
    peer: UnixPeer,
    frame: Vec<u8>,
    written: usize,
    write_by: Instant,
    /// The peer has closed its end. It may have said why before that.
    is_deaf: bool,
}

fn is_gone(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
    )
}

impl Connection {
    pub(crate) fn new(stream: UnixStream, peer: UnixPeer) -> Self {
        Self {
            stream,
            peer,
            frame: Vec::new(),
            written: 0,
            write_by: Instant::now(),
            is_deaf: false,
        }
    }

    pub fn peer(&self) -> UnixPeer {
        self.peer
    }

    /// Whether a frame is not written completely.
    pub fn is_writing(&self) -> bool {
        self.written < self.frame.len()
    }

    /// Write this frame during the next calls of [`exchange`](Self::exchange). Its time
    /// starts now. A peer that has closed its end gets nothing, and that is no error.
    ///
    /// # Panics
    ///
    /// If [`is_writing`](Self::is_writing), because the stream would be corrupt.
    pub fn start_frame(&mut self, frame: Vec<u8>) {
        assert!(!self.is_writing(), "the last frame is not written yet");
        self.written = 0;
        self.write_by = Instant::now() + WRITE_TIMEOUT;
        self.frame = if self.is_deaf { Vec::new() } else { frame };
    }

    /// Write, read if `read` is set, and wait until one of them made progress.
    ///
    /// Cancel safe: a call that is dropped has lost no byte in either direction.
    pub async fn exchange(&mut self, read: bool, until: Option<Instant>) -> io::Result<Progress> {
        loop {
            let writing = self.is_writing();
            if writing && Instant::now() >= self.write_by {
                return Ok(Progress::Stalled);
            }
            let deadline = until
                .into_iter()
                .chain(writing.then_some(self.write_by))
                .min();
            let interest = match (read, writing) {
                (true, true) => Interest::READABLE | Interest::WRITABLE,
                (true, false) => Interest::READABLE,
                (false, true) => Interest::WRITABLE,
                (false, false) => {
                    if let Some(deadline) = deadline {
                        sleep_until(deadline).await;
                    }
                    return Ok(Progress::Idle);
                }
            };
            let ready = self.stream.ready(interest);
            match deadline {
                None => drop(ready.await?),
                Some(deadline) => match timeout_at(deadline, ready).await {
                    Ok(ready) => drop(ready?),
                    Err(_) if self.is_writing() && deadline >= self.write_by => {
                        return Ok(Progress::Stalled);
                    }
                    Err(_) => return Ok(Progress::Idle),
                },
            }
            if writing && self.try_write()? {
                return Ok(Progress::Written);
            }
            if read {
                if let Some(progress) = self.try_read()? {
                    return Ok(progress);
                }
            }
        }
    }

    /// Returns whether the frame is done.
    fn try_write(&mut self) -> io::Result<bool> {
        match self.stream.try_write(&self.frame[self.written..]) {
            Ok(count) => self.written += count,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) if is_gone(&error) => {
                self.is_deaf = true;
                self.written = self.frame.len();
            }
            Err(error) => return Err(error),
        }
        if self.is_writing() {
            return Ok(false);
        }
        // A long frame does not keep its memory.
        self.frame = Vec::new();
        self.written = 0;
        Ok(true)
    }

    fn try_read(&mut self) -> io::Result<Option<Progress>> {
        let mut buffer = vec![0; READ_BYTES];
        match self.stream.try_read(&mut buffer) {
            Ok(0) => Ok(Some(Progress::EndOfStream)),
            Ok(count) => {
                buffer.truncate(count);
                Ok(Some(Progress::Received(buffer)))
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(error) if is_gone(&error) => Ok(Some(Progress::EndOfStream)),
            Err(error) => Err(error),
        }
    }
}
