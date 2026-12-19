//! One HTTP/1 parser for the separate login callback and session listeners.
//! Each listener brings its own request checks and response handler.

use futures_util::future::BoxFuture;
use http_body_util::combinators::UnsyncBoxBody;
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{convert::Infallible, time::Duration};
use tokio::net::TcpStream;

pub(super) type Answer = Response<UnsyncBoxBody<Bytes, Infallible>>;
type Handler<'a> =
    dyn Fn(Request<Incoming>) -> BoxFuture<'a, Result<Answer, Infallible>> + Sync + 'a;

pub(super) async fn serve(stream: TcpStream, max_buffer: usize, handler: &Handler<'_>) {
    let _ = hyper::server::conn::http1::Builder::new()
        .keep_alive(false)
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(5))
        .max_buf_size(max_buffer)
        .serve_connection(TokioIo::new(stream), service_fn(handler))
        .await;
}
