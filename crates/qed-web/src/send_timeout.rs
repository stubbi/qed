//! A connection whose client stops taking its response is closed. A write that makes no progress
//! for the limit fails, so hyper ends the connection and drops the response body, and with it a
//! download's place in [`crate::downloads`]. nginx's `send_timeout` works the same way: the limit
//! runs between two successive writes, not over the whole response.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Sleep;

/// How long a write may wait for the client to take bytes: the downloads' idle limit.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(60);

/// `io`, whose writes fail once one has waited `limit` without progress.
pub struct SendTimeout<T> {
    io: T,
    limit: Duration,
    waiting: Option<Pin<Box<Sleep>>>,
}

impl<T> SendTimeout<T> {
    pub fn new(io: T, limit: Duration) -> SendTimeout<T> {
        SendTimeout {
            io,
            limit,
            waiting: None,
        }
    }

    /// A write's result: progress resets the timer; a write that waits starts it, and fails once
    /// it has run out.
    fn progress<R>(&mut self, p: Poll<io::Result<R>>, cx: &mut Context<'_>) -> Poll<io::Result<R>> {
        if p.is_ready() {
            self.waiting = None;
            return p;
        }
        let limit = self.limit;
        let timer = self
            .waiting
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        match timer.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("the client took nothing for {} s", limit.as_secs_f64()),
            ))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for SendTimeout<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for SendTimeout<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        let p = Pin::new(&mut this.io).poll_write(cx, buf);
        this.progress(p, cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        let p = Pin::new(&mut this.io).poll_write_vectored(cx, bufs);
        this.progress(p, cx)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let p = Pin::new(&mut this.io).poll_flush(cx);
        this.progress(p, cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        let p = Pin::new(&mut this.io).poll_shutdown(cx);
        this.progress(p, cx)
    }
}

/// A TCP listener whose connections are [`SendTimeout`]s.
pub struct Listener {
    inner: TcpListener,
    limit: Duration,
}

impl Listener {
    pub fn new(inner: TcpListener, limit: Duration) -> Listener {
        Listener { inner, limit }
    }
}

impl axum::serve::Listener for Listener {
    type Io = SendTimeout<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (io, addr) = axum::serve::Listener::accept(&mut self.inner).await;
        (SendTimeout::new(io, self.limit), addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// Serve `app` on `listener` with connect info, so that handlers see the peer's `SocketAddr`, and
/// with every connection's writes bounded by `limit`.
pub async fn serve(
    listener: TcpListener,
    limit: Duration,
    app: axum::Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    use axum::serve::ListenerExt;
    // axum hands a listener's `SocketAddr` to handlers as `ConnectInfo` for `TcpListener` and for
    // any listener wrapped by `tap_io`; the closure has nothing to do.
    let listener = Listener::new(listener, limit).tap_io(|_| ());
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A write the client takes nothing of fails at the limit.
    #[tokio::test]
    async fn a_write_the_client_never_takes_fails_at_the_limit() {
        let (server, _client) = tokio::io::duplex(64);
        let mut io = SendTimeout::new(server, Duration::from_millis(100));
        let started = std::time::Instant::now();
        let e = tokio::time::timeout(Duration::from_secs(5), io.write_all(&[7; 4096]))
            .await
            .expect("the write fails within 5 s")
            .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(100) && waited < Duration::from_secs(5),
            "{waited:?}"
        );
    }

    /// Vectored writes, which hyper uses on TCP, fail at the limit the same way.
    #[tokio::test]
    async fn a_vectored_write_the_client_never_takes_fails_at_the_limit() {
        let (server, _client) = tokio::io::duplex(64);
        let mut io = SendTimeout::new(server, Duration::from_millis(100));
        let data = [7u8; 4096];
        let wrote = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let n = io.write_vectored(&[io::IoSlice::new(&data)]).await?;
                assert!(n > 0, "the duplex takes bytes until it is full");
            }
            #[allow(unreachable_code)]
            Ok::<(), io::Error>(())
        })
        .await
        .expect("the write fails within 5 s");
        assert_eq!(wrote.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }

    /// A client that takes bytes now and then, each time within the limit, gets the whole, however
    /// long it takes.
    #[tokio::test]
    async fn a_client_that_keeps_taking_bytes_gets_the_whole() {
        let (server, mut client) = tokio::io::duplex(64);
        let mut io = SendTimeout::new(server, Duration::from_millis(100));
        let reader = tokio::spawn(async move {
            let mut got = Vec::new();
            let mut buf = [0u8; 64];
            loop {
                tokio::time::sleep(Duration::from_millis(40)).await;
                match client.read(&mut buf).await.unwrap() {
                    0 => break got,
                    n => got.extend_from_slice(&buf[..n]),
                }
            }
        });
        // 10 reads of 64 bytes at 40 ms each: 400 ms, four times the limit.
        io.write_all(&[7; 640])
            .await
            .expect("no write waits 100 ms");
        io.shutdown().await.unwrap();
        drop(io);
        assert_eq!(reader.await.unwrap().len(), 640);
    }
}
