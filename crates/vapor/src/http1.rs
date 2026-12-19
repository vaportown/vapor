//! One HTTP/1 driver for an already connected socket. The caller chooses
//! the endpoint, TLS, credentials, and timeouts. No socket or request state
//! is shared between callers.

use http_body_util::combinators::UnsyncBoxBody;
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use std::io;
use tokio::io::{AsyncRead, AsyncWrite};

pub(crate) trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<S: AsyncRead + AsyncWrite + Unpin + Send> Stream for S {}

pub(crate) type Body = UnsyncBoxBody<Bytes, io::Error>;

// Erase socket and body types at the boundary so local sockets, TCP, and
// TLS do not each link a separate copy of Hyper's parser and dispatcher.
pub(crate) async fn sender(
    socket: Box<dyn Stream>,
) -> Result<http1::SendRequest<Body>, hyper::Error> {
    let (sender, connection) = http1::handshake(TokioIo::new(socket)).await?;
    tokio::spawn(connection);
    Ok(sender)
}
