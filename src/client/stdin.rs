//! The process's stdin, read so that it never holds up the process's exit.
//!
//! `tokio::io::stdin()` reads on the runtime's blocking pool, and a runtime
//! waits for that pool when it shuts down. A client that ended by itself while
//! its parent kept the pipe open (a stream that a newer one replaced, a server
//! that went away) therefore hung until the parent closed the pipe. This
//! reader uses a thread of its own, which ends with the process.

use std::io::Read;
use std::pin::Pin;
use std::task::{ready, Context, Poll};

use tokio::io::{AsyncRead, BufReader, ReadBuf};
use tokio::sync::mpsc;

/// Bytes the thread reads at a time.
const CHUNK: usize = 8 * 1024;

/// What the reading thread passes on: bytes, or the error that ended it.
type Chunk = std::io::Result<Vec<u8>>;

/// The async end of a blocking reader on its own thread; see the [module](self).
#[derive(Debug)]
pub(super) struct Detached {
    chunks: mpsc::Receiver<Chunk>,
    /// The chunk being handed out, and how much of it has been.
    current: Vec<u8>,
    taken: usize,
}

/// The process's stdin. Call it once: two readers would split the input.
pub(super) fn stdin() -> BufReader<Detached> {
    BufReader::new(Detached::spawn(std::io::stdin()))
}

impl Detached {
    /// Read `source` on a new thread, which ends at end of input, at an error,
    /// or at the first chunk read after this reader is dropped.
    fn spawn(source: impl Read + Send + 'static) -> Self {
        // One chunk in the channel and one in the thread's hands at most, so
        // an unread pipe still pushes back on its writer.
        let (tx, chunks) = mpsc::channel(1);
        let failed = tx.clone();
        let started = std::thread::Builder::new()
            .name("client-stdin".into())
            .spawn(move || read_all(source, &tx));
        if let Err(e) = started {
            // The channel is empty, so there is room.
            let _ = failed.try_send(Err(e));
        }
        Self {
            chunks,
            current: Vec::new(),
            taken: 0,
        }
    }
}

fn read_all(mut source: impl Read, tx: &mpsc::Sender<Chunk>) {
    let mut buf = vec![0; CHUNK];
    loop {
        let chunk = match source.read(&mut buf) {
            Ok(0) => return,
            Ok(n) => Ok(buf[..n].to_vec()),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => Err(e),
        };
        let last = chunk.is_err();
        if tx.blocking_send(chunk).is_err() || last {
            return;
        }
    }
}

impl AsyncRead for Detached {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.taken == self.current.len() {
            match ready!(self.chunks.poll_recv(cx)) {
                Some(chunk) => {
                    self.current = chunk?;
                    self.taken = 0;
                }
                None => return Poll::Ready(Ok(())),
            }
        }
        let n = buf.remaining().min(self.current.len() - self.taken);
        buf.put_slice(&self.current[self.taken..self.taken + n]);
        self.taken += n;
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};

    /// Hands out its parts one read at a time, then ends or fails.
    struct Parts(Vec<Vec<u8>>, Option<std::io::ErrorKind>);

    impl Read for Parts {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() {
                return self.1.take().map_or(Ok(0), |kind| Err(kind.into()));
            }
            let part = self.0.remove(0);
            buf[..part.len()].copy_from_slice(&part);
            Ok(part.len())
        }
    }

    #[tokio::test]
    async fn lines_split_across_reads_come_out_whole_and_in_order() {
        let parts = ["on", "e\ntw", "o\nthree"].map(|p| p.as_bytes().to_vec());
        let mut lines = BufReader::new(Detached::spawn(Parts(parts.into(), None))).lines();
        for wanted in ["one", "two", "three"] {
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some(wanted));
        }
        assert_eq!(lines.next_line().await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_reader_smaller_than_a_chunk_loses_nothing() {
        let sent: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        let mut reader = Detached::spawn(std::io::Cursor::new(sent.clone()));
        let (mut got, mut buf) = (Vec::new(), [0; 7]);
        loop {
            let n = reader.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        assert!(got == sent, "{} of {} bytes", got.len(), sent.len());
    }

    #[tokio::test]
    async fn a_read_error_arrives_after_the_bytes_before_it() {
        let failing = Parts(vec![b"kept\n".to_vec()], Some(std::io::ErrorKind::Other));
        let mut lines = BufReader::new(Detached::spawn(failing)).lines();
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("kept"));
        assert!(lines.next_line().await.is_err());
    }

    /// The bug itself: a runtime must shut down while a read is still waiting.
    #[test]
    fn a_read_that_never_returns_does_not_hold_up_the_runtime() {
        struct Never(std::sync::mpsc::Receiver<()>);
        impl Read for Never {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                let _ = self.0.recv();
                Ok(0)
            }
        }
        let (release, held) = std::sync::mpsc::channel();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                let mut reader = Detached::spawn(Never(held));
                let read = reader.read_u8();
                assert!(tokio::time::timeout(Duration::from_millis(50), read)
                    .await
                    .is_err());
            });
            drop(runtime);
            done.send(()).unwrap();
        });
        let ended = finished.recv_timeout(Duration::from_secs(10));
        drop(release);
        assert!(ended.is_ok(), "the runtime waited for the read");
    }
}
