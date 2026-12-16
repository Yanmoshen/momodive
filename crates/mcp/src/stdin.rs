//! Stdin that stops all work the moment the client closes it. The SDK first
//! waits some seconds for calls that are not answered yet, but Claude Code
//! ends the process after 0.3 seconds, and a held key must not stay down.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use momodive_core::Service;
use tokio::io::{AsyncRead, ReadBuf};

pub struct Stdin {
    inner: tokio::io::Stdin,
    /// Taken when stdin has ended.
    service: Option<Service>,
}

impl Stdin {
    pub fn new(service: Service) -> Stdin {
        Stdin {
            inner: tokio::io::stdin(),
            service: Some(service),
        }
    }
}

impl AsyncRead for Stdin {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let me = self.get_mut();
        let (before, room) = (buf.filled().len(), buf.remaining());
        let read = Pin::new(&mut me.inner).poll_read(cx, buf);
        let ended = match &read {
            Poll::Ready(Ok(())) => room > 0 && buf.filled().len() == before,
            Poll::Ready(Err(_)) => true,
            Poll::Pending => false,
        };
        if ended && let Some(service) = me.service.take() {
            // It waits for the engine, which a poll must not.
            std::thread::spawn(move || service.shut_down());
        }
        read
    }
}
