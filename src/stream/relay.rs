//! One idle deadline for the whole tunnel. Traffic in either direction keeps it alive.
use pingora::protocols::Stream;
use std::{
    io,
    pin::Pin,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf, copy_bidirectional},
    net::TcpStream,
    time::{Instant, sleep_until},
};

// Use Tokio's bidirectional copy for backpressure, flushing and TCP half-closes.
// Only the upstream needs instrumentation. No extra tasks or per-packet timers.
struct Activity<'a> {
    socket: TcpStream,
    start: Instant,
    last: &'a AtomicU64,
}
impl Activity<'_> {
    fn touch(&self) {
        self.last
            .store(self.start.elapsed().as_millis() as u64, Relaxed)
    }
}
impl AsyncRead for Activity<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.socket).poll_read(cx, buf);
        if buf.filled().len() > before {
            self.touch();
        }
        result
    }
}
impl AsyncWrite for Activity<'_> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.socket).poll_write(cx, buf);
        if matches!(result, Poll::Ready(Ok(n)) if n > 0) {
            self.touch();
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

pub async fn copy(client: &mut Stream, socket: TcpStream, idle: Duration) -> io::Result<()> {
    let last = AtomicU64::new(0);
    let start = Instant::now();
    let mut upstream = Activity {
        socket,
        start,
        last: &last,
    };
    let expired = async {
        let mut deadline = start + idle;
        loop {
            sleep_until(deadline).await;
            deadline = start + Duration::from_millis(last.load(Relaxed)) + idle;
            if Instant::now() >= deadline {
                return;
            }
        }
    };
    tokio::select! {
        result = copy_bidirectional(client, &mut upstream) => result.map(|_| ()),
        _ = expired => Ok(()),
    }
}
