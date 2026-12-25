//! Bytes of one authenticated connection.

use std::fmt;
use std::future::poll_fn;
use std::io;
use std::pin::Pin;
use std::task::{ready, Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::{timeout_at, Instant};

use crate::policy::PeerIdentity;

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

pub(crate) trait Stream: AsyncRead + AsyncWrite + fmt::Debug + Send + Sync + Unpin {}

impl<T: AsyncRead + AsyncWrite + fmt::Debug + Send + Sync + Unpin> Stream for T {}

/// Whether the peer is told that nothing more comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shutdown {
    No,
    /// After the frame that is being written.
    Wanted,
    Done,
}

/// A stream whose peer was authenticated.
///
/// It holds at most one frame that is not written yet. What waits behind it stays with the
/// session, which can still replace or drop it.
#[derive(Debug)]
pub struct Connection {
    stream: Box<dyn Stream>,
    peer: PeerIdentity,
    input: Box<[u8]>,
    /// Empty if there is nothing to write. It stays until it is flushed, because TLS has
    /// a buffer of its own.
    frame: Vec<u8>,
    written: usize,
    write_by: Instant,
    /// The peer has closed its end. It may have said why before that.
    is_deaf: bool,
    shutdown: Shutdown,
}

fn is_gone(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
    )
}

impl Connection {
    pub(crate) fn new(stream: impl Stream + 'static, peer: PeerIdentity) -> Self {
        Self {
            stream: Box::new(stream),
            peer,
            input: vec![0; READ_BYTES].into(),
            frame: Vec::new(),
            written: 0,
            write_by: Instant::now(),
            is_deaf: false,
            shutdown: Shutdown::No,
        }
    }

    pub fn peer(&self) -> &PeerIdentity {
        &self.peer
    }

    /// Whether a frame is not written completely.
    pub fn is_writing(&self) -> bool {
        !self.frame.is_empty()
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

    /// Tell the peer that nothing more comes, after the frame that is being written. The
    /// next calls of [`exchange`](Self::exchange) do it. Do not start another frame.
    pub fn shut_down(&mut self) {
        if self.shutdown == Shutdown::No {
            self.shutdown = Shutdown::Wanted;
        }
    }

    /// Write, read if `read` is set, and wait until one of them made progress.
    ///
    /// Cancel safe: a call that is dropped has lost no byte in either direction.
    pub async fn exchange(&mut self, read: bool, until: Option<Instant>) -> io::Result<Progress> {
        let writing = self.is_writing();
        if writing && Instant::now() >= self.write_by {
            return Ok(Progress::Stalled);
        }
        let deadline = until
            .into_iter()
            .chain(writing.then_some(self.write_by))
            .min();
        let has_work = read || writing || self.shutdown == Shutdown::Wanted;
        let work = poll_fn(|cx| self.poll_exchange(cx, read));
        let Some(deadline) = deadline else {
            return if has_work {
                work.await
            } else {
                Ok(Progress::Idle)
            };
        };
        match timeout_at(deadline, work).await {
            Ok(progress) => progress,
            Err(_) if self.is_writing() && deadline >= self.write_by => Ok(Progress::Stalled),
            Err(_) => Ok(Progress::Idle),
        }
    }

    /// Finish the frame that is being written and end the connection. Drop it afterwards.
    ///
    /// A local peer can read what was written after this end is gone. TCP may throw it
    /// away if input is left unread, so for a remote peer this also ends the output and
    /// drops input until the peer closes its end. It never waits longer than `until`.
    pub(crate) async fn finish(&mut self, until: Instant) {
        let mut reads = matches!(self.peer, PeerIdentity::MutualTls(_));
        if reads {
            self.shut_down();
        }
        while (self.is_writing() || self.shutdown == Shutdown::Wanted || reads)
            && Instant::now() < until
        {
            match self.exchange(reads, Some(until)).await {
                Ok(Progress::Received(_) | Progress::Written) => {}
                Ok(Progress::EndOfStream) => reads = false,
                Ok(Progress::Idle | Progress::Stalled) | Err(_) => return,
            }
        }
    }

    fn poll_exchange(&mut self, cx: &mut Context<'_>, read: bool) -> Poll<io::Result<Progress>> {
        if self.is_writing() {
            if let Poll::Ready(result) = self.poll_frame(cx) {
                return Poll::Ready(result.map(|()| Progress::Written));
            }
        } else if self.shutdown == Shutdown::Wanted {
            // An error means that the peer is gone, which reading tells too.
            if Pin::new(&mut self.stream).poll_shutdown(cx).is_ready() {
                self.shutdown = Shutdown::Done;
                if !read {
                    return Poll::Ready(Ok(Progress::Written));
                }
            }
        }
        if read {
            return self.poll_input(cx);
        }
        Poll::Pending
    }

    /// Ready when the frame is done.
    fn poll_frame(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let result = loop {
            let stream = Pin::new(&mut self.stream);
            let rest = &self.frame[self.written..];
            if rest.is_empty() {
                break ready!(stream.poll_flush(cx));
            }
            match ready!(stream.poll_write(cx, rest)) {
                Ok(0) => break Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => self.written += count,
                Err(error) => break Err(error),
            }
        };
        match result {
            Err(error) if is_gone(&error) => self.is_deaf = true,
            result => result?,
        }
        // A long frame does not keep its memory.
        self.frame = Vec::new();
        self.written = 0;
        Poll::Ready(Ok(()))
    }

    fn poll_input(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<Progress>> {
        let mut buffer = ReadBuf::new(&mut self.input);
        Poll::Ready(
            match ready!(Pin::new(&mut self.stream).poll_read(cx, &mut buffer)) {
                Ok(()) if buffer.filled().is_empty() => Ok(Progress::EndOfStream),
                Ok(()) => Ok(Progress::Received(buffer.filled().to_vec())),
                // TLS reports a peer that ended without saying so in its own way. The
                // session notices if a frame was cut.
                Err(error) if is_gone(&error) || error.kind() == io::ErrorKind::UnexpectedEof => {
                    Ok(Progress::EndOfStream)
                }
                Err(error) => Err(error),
            },
        )
    }
}
