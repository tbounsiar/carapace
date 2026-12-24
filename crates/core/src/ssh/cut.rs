//! A byte stream that can be closed from outside. russh runs a connection in a spawned task that
//! owns its stream and outlives a cancelled connect, and a channel of another connection has no
//! socket to shut down, so the stream itself is made to fail.

use std::future::Future as _;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use tokio::io::{
    AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf, copy, split,
};
use tokio::sync::{oneshot, watch};

pub trait Wire: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Wire for T {}

#[derive(Default)]
struct State {
    cut: bool,
    /// russh reads and writes from two halves, which may wait in different tasks.
    reader: Option<Waker>,
    writer: Option<Waker>,
}

type Shared = Arc<Mutex<State>>;

fn lock(state: &Shared) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Cuttable {
    inner: Box<dyn Wire>,
    state: Shared,
    /// Dropped with the stream, which tells the [`Cutter`].
    _open: oneshot::Sender<()>,
}

/// Cuts the stream when dropped.
pub struct Cutter {
    state: Shared,
    armed: bool,
    open: oneshot::Receiver<()>,
}

pub fn cuttable(inner: impl Wire + 'static) -> (Cuttable, Cutter) {
    let state = Shared::default();
    let (open, dropped) = oneshot::channel();
    (
        Cuttable {
            inner: Box::new(inner),
            state: state.clone(),
            _open: open,
        },
        Cutter {
            state,
            armed: true,
            open: dropped,
        },
    )
}

impl Cutter {
    /// Resolves once the connection let go of the stream; nothing is left to cut.
    pub async fn closed(&mut self) {
        if self.armed {
            let _ = (&mut self.open).await;
            self.armed = false;
        }
    }
}

impl Cutter {
    /// Resolves once the stream is dropped, and never cuts it.
    fn watch(mut self) -> impl Future<Output = ()> + use<> {
        self.armed = false;
        let open = std::mem::replace(&mut self.open, oneshot::channel().1);
        async move {
            let _ = open.await;
        }
    }
}

impl Drop for Cutter {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (reader, writer) = {
            let mut state = lock(&self.state);
            state.cut = true;
            (state.reader.take(), state.writer.take())
        };
        for waker in [reader, writer].into_iter().flatten() {
            waker.wake();
        }
    }
}

/// Bytes a server may send ahead of a handshake that is not reading.
const AHEAD: usize = 256 * 1024;

/// How long the last bytes of a closed connection may take to leave.
const FLUSH: Duration = Duration::from_secs(2);

/// Reads `channel` ahead of its user. russh delivers a channel's data from the loop that serves
/// the whole connection: a channel nobody reads, as during a host key prompt, would stall every
/// other one of the jump host. Until `ready` turns true, a server that sends more than fits is
/// dropped instead; after that it is slowed down like any other.
pub fn read_ahead(channel: impl Wire + 'static, ready: watch::Receiver<bool>) -> impl Wire {
    let (near, far) = tokio::io::duplex(AHEAD);
    let (near, near_end) = cuttable(near);
    let dropped = near_end.watch();
    tokio::spawn(async move {
        let (mut from_channel, mut to_channel) = split(channel);
        let (mut from_user, mut to_user) = split(far);
        let down = async {
            let mut buf = vec![0; 32 * 1024];
            loop {
                let n = match from_channel.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                let write = to_user.write_all(&buf[..n]);
                tokio::pin!(write);
                let done = std::future::poll_fn(|cx| {
                    Poll::Ready(match write.as_mut().poll(cx) {
                        Poll::Ready(r) => Some(r.is_ok()),
                        Poll::Pending => None,
                    })
                });
                match done.await {
                    Some(true) => {}
                    Some(false) => return,
                    None if !*ready.borrow() => {
                        log::warn!("a server sent too much before its handshake ended");
                        return;
                    }
                    None if write.await.is_err() => return,
                    None => {}
                }
            }
        };
        let up = async {
            let _ = copy(&mut from_user, &mut to_channel).await;
            let _ = to_channel.shutdown().await;
        };
        // A hung server takes nothing: what is left for it cannot keep the channel open.
        let abandoned = async {
            dropped.await;
            tokio::time::sleep(FLUSH).await;
        };
        // Either end closed ends the connection: SSH has no use for half of one.
        tokio::select! {
            () = down => {}
            () = up => {}
            () = abandoned => {}
        }
    });
    near
}

fn aborted<T>() -> Poll<io::Result<T>> {
    Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()))
}

impl AsyncRead for Cuttable {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        {
            let mut state = lock(&self.state);
            if state.cut {
                return aborted();
            }
            state.reader = Some(cx.waker().clone());
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl Cuttable {
    /// `false` once cut; otherwise the writer is woken by a later cut.
    fn writable(&self, cx: &Context<'_>) -> bool {
        let mut state = lock(&self.state);
        if !state.cut {
            state.writer = Some(cx.waker().clone());
        }
        !state.cut
    }
}

impl AsyncWrite for Cuttable {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if !self.writable(cx) {
            return aborted();
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.writable(cx) {
            return aborted();
        }
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    /// Goes through after a cut too: it is how the peer learns the stream is over.
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_cut_ends_a_pending_read_and_later_writes() {
        let (near, mut far) = tokio::io::duplex(64);
        let (stream, cutter) = cuttable(near);
        let (mut read, mut write) = tokio::io::split(stream);
        write.write_all(b"hi").await.unwrap();
        let mut two = [0; 2];
        far.read_exact(&mut two).await.unwrap();
        let reading = tokio::spawn(async move { read.read_u8().await });
        tokio::task::yield_now().await;
        drop(cutter);
        let err = reading.await.unwrap().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
        assert!(write.write_all(b"x").await.is_err());
    }

    #[tokio::test]
    async fn a_cutter_sees_the_stream_let_go() {
        let (near, _far) = tokio::io::duplex(64);
        let (stream, mut cutter) = cuttable(near);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), cutter.closed())
                .await
                .is_err()
        );
        drop(stream);
        cutter.closed().await;
        assert!(!cutter.armed);
    }

    #[tokio::test]
    async fn a_server_flooding_a_stalled_handshake_is_dropped() {
        let (channel, mut server) = tokio::io::duplex(1024);
        let (_ready, handshake) = watch::channel(false);
        let mut user = read_ahead(channel, handshake);
        let flood = vec![7; AHEAD * 2];
        assert!(server.write_all(&flood).await.is_err());
        // What fitted is still delivered, then the stream ends.
        let mut got = Vec::new();
        user.read_to_end(&mut got).await.unwrap();
        assert!(got.len() <= AHEAD);
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_reads_nothing_does_not_hold_a_dropped_stream() {
        let (channel, mut server) = tokio::io::duplex(1024);
        let (_ready, open) = watch::channel(true);
        let mut user = read_ahead(channel, open);
        let fill = vec![7; AHEAD * 4];
        let full = tokio::time::timeout(Duration::from_secs(1), user.write_all(&fill)).await;
        assert!(full.is_err());
        drop(user);
        tokio::time::sleep(FLUSH * 2).await;
        assert!(server.write_all(b"x").await.is_err());
    }

    #[tokio::test]
    async fn a_slow_user_of_an_open_connection_loses_nothing() {
        let (channel, mut server) = tokio::io::duplex(1024);
        let (_ready, open) = watch::channel(true);
        let mut user = read_ahead(channel, open);
        let sent = tokio::spawn(async move {
            server.write_all(&vec![7; AHEAD * 2]).await.unwrap();
            let mut two = [0; 2];
            server.read_exact(&mut two).await.unwrap();
            two
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut got = vec![0; AHEAD * 2];
        user.read_exact(&mut got).await.unwrap();
        user.write_all(b"ok").await.unwrap();
        assert_eq!(&sent.await.unwrap(), b"ok");
    }
}
