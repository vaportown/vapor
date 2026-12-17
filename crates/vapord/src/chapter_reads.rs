// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Concurrent reads of the same verified chapter may share the Trail subprocess.
//! Redaction and final source checks belong to each caller.

use axum::body::Bytes;
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use std::sync::Arc;
use std::{future::Future, sync::Mutex};
use tokio::sync::{Semaphore, SemaphorePermit};
use vapor_proto::chapters::PendingTurn;
use vapor_search::history::DigestSource;
use vapor_store::mission_effects::digest::Reserved;

/// This checked preview lives only while its authorized inference is in flight.
/// A caller must also verify the source revision and host binding on every read.
pub(super) struct Preview {
    pub session: String,
    pub revision: String,
    pub previous: u64,
    pub turn: PendingTurn,
}

pub(super) struct Inference<'a> {
    registry: &'a ChapterReads,
    preview: Arc<Preview>,
}

impl Drop for Inference<'_> {
    fn drop(&mut self) {
        self.registry
            .previews
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|item| !Arc::ptr_eq(item, &self.preview));
    }
}

const MAX_READERS: usize = 8;
pub(super) type Witness = [u8; 32];
type Read = Shared<BoxFuture<'static, Option<Bytes>>>;

struct Flight {
    witness: Witness,
    read: Read,
    waiters: usize,
}

pub(crate) struct ChapterReads {
    available: Semaphore,
    flights: Mutex<Vec<Flight>>,
    previews: Mutex<Vec<Arc<Preview>>>,
}

impl Default for ChapterReads {
    fn default() -> Self {
        Self {
            available: Semaphore::new(MAX_READERS),
            flights: Mutex::default(),
            previews: Mutex::default(),
        }
    }
}

impl ChapterReads {
    /// Only a granted reservation may expose the original. The preview ends
    /// before the caller releases the lease, records usage, or publishes.
    pub(crate) async fn call_digest<T, F: Future<Output = Result<T, &'static str>>>(
        &self,
        source: &DigestSource,
        previous: u64,
        (request, response): (&str, &str),
        reservation: impl Future<Output = Result<Reserved, &'static str>>,
        infer: impl FnOnce() -> F,
    ) -> Result<T, &'static str> {
        // Keep the entire scrubbed Trail input and up to 32 captions for local
        // connection checks. Only the provider sees a bounded excerpt.
        if request.len().saturating_add(response.len()) > 80 * 1024 {
            return Err("unqualified");
        }
        match reservation.await? {
            Reserved::Granted => {}
            Reserved::Refused(reason) => return Err(reason),
        }
        let _preview = self.begin(source, previous, request, response);
        infer().await
    }

    pub(super) fn begin(
        &self,
        source: &DigestSource,
        previous: u64,
        request: &str,
        response: &str,
    ) -> Inference<'_> {
        let preview = Arc::new(Preview {
            session: source.session_id.clone(),
            revision: source.source_revision.clone(),
            previous,
            turn: PendingTurn {
                turn: source.turn as u32,
                exchange_id: source.exchange_id.clone(),
                request: request.to_owned(),
                response: response.to_owned(),
            },
        });
        self.previews
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(preview.clone());
        Inference {
            registry: self,
            preview,
        }
    }

    pub(super) fn pending(&self, sid: &str) -> Option<Arc<Preview>> {
        self.previews
            .lock()
            .ok()?
            .iter()
            .rev()
            .find(|preview| preview.session == sid)
            .cloned()
    }

    pub(super) fn admit(&self) -> Option<Caller<'_>> {
        Some(Caller {
            reads: self,
            _permit: self.available.try_acquire().ok()?,
        })
    }
}

/// Bound the whole request, including the lane snapshot and each waiter's redaction.
pub(super) struct Caller<'a> {
    reads: &'a ChapterReads,
    _permit: SemaphorePermit<'a>,
}

impl Caller<'_> {
    pub(super) async fn read(
        &self,
        witness: Option<Witness>,
        work: impl Future<Output = Option<Bytes>> + Send + 'static,
    ) -> Option<Bytes> {
        let Some(witness) = witness else {
            return work.await;
        };
        // A flight is polled only by the requests that still need it. No background
        // job or previously completed answer can outlive the last caller.
        let read = {
            let mut flights = self.reads.flights.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(flight) = flights
                .iter_mut()
                .find(|f| f.witness == witness && f.read.peek().is_none())
            {
                // A joined caller can release its own input before waiting.
                drop(work);
                flight.waiters += 1;
                flight.read.clone()
            } else {
                let read = work.boxed().shared();
                flights.push(Flight {
                    witness,
                    read: read.clone(),
                    waiters: 1,
                });
                read
            }
        };
        let mut waiter = Waiter {
            reads: self.reads,
            read,
            finished: false,
        };
        let result = waiter.read.clone().await;
        waiter.finished = true;
        result
    }
}

struct Waiter<'a> {
    reads: &'a ChapterReads,
    read: Read,
    finished: bool,
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        let mut flights = self.reads.flights.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = flights.iter().position(|f| f.read.ptr_eq(&self.read)) {
            flights[i].waiters -= 1;
            if flights[i].waiters == 0 || self.finished {
                flights.swap_remove(i);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::poll;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::sync::Notify;

    #[tokio::test]
    async fn preview_only_spans_granted_inference() {
        let reads = ChapterReads::default();
        let source = DigestSource {
            session_id: "chosen".into(),
            exchange_id: "exchange".into(),
            source_revision: "revision".into(),
            turn: 1,
            previous_exchange_id: None,
            member_exchange_ids: vec![],
            local_status: None,
            started_at_secs: 0,
            project: None,
        };
        for granted in [false, true] {
            let reservation = Notify::new();
            let provider = Notify::new();
            let accounting = Notify::new();
            let job = async {
                let result = reads
                    .call_digest(
                        &source,
                        0,
                        ("request", "response"),
                        async {
                            reservation.notified().await;
                            Ok(if granted {
                                Reserved::Granted
                            } else {
                                Reserved::Refused("budget")
                            })
                        },
                        || async {
                            assert!(granted, "a refused reservation started inference");
                            provider.notified().await;
                            Ok(())
                        },
                    )
                    .await;
                accounting.notified().await;
                result
            };
            tokio::pin!(job);
            assert!(poll!(&mut job).is_pending());
            assert!(reads.pending("chosen").is_none(), "waiting for reservation");
            reservation.notify_one();
            assert!(poll!(&mut job).is_pending());
            assert_eq!(reads.pending("chosen").is_some(), granted);
            if granted {
                provider.notify_one();
                assert!(poll!(&mut job).is_pending());
            }
            assert!(reads.pending("chosen").is_none(), "waiting for accounting");
            accounting.notify_one();
            assert_eq!(job.await, if granted { Ok(()) } else { Err("budget") });
        }
        {
            let cancelled = reads.call_digest(
                &source,
                0,
                ("request", "response"),
                async { Ok(Reserved::Granted) },
                std::future::pending::<Result<(), &'static str>>,
            );
            tokio::pin!(cancelled);
            assert!(poll!(&mut cancelled).is_pending());
            assert!(reads.pending("chosen").is_some());
        }
        assert!(reads.pending("chosen").is_none());
        let long = format!("{}Which plan?", "字".repeat(14_000));
        reads
            .call_digest(
                &source,
                0,
                ("request", &long),
                async { Ok(Reserved::Granted) },
                || async {
                    assert_eq!(reads.pending("chosen").unwrap().turn.response, long);
                    Ok(())
                },
            )
            .await
            .unwrap();
        assert!(reads.pending("chosen").is_none());
        let oversized = "a".repeat(80 * 1024 + 1);
        assert_eq!(
            reads
                .call_digest(
                    &source,
                    0,
                    (&oversized, "response"),
                    async { panic!("oversized request reserved a helper") },
                    || async { Ok(()) },
                )
                .await,
            Err("unqualified")
        );
    }

    #[test]
    fn pending_evidence_disappears_even_if_a_reader_keeps_a_reference() {
        let reads = ChapterReads::default();
        let source = DigestSource {
            session_id: "chosen".into(),
            exchange_id: "exchange".into(),
            source_revision: "revision".into(),
            turn: 2,
            previous_exchange_id: Some("previous".into()),
            member_exchange_ids: vec![],
            local_status: None,
            started_at_secs: 0,
            project: None,
        };
        let first = reads.begin(&source, 1, "request", &"測".repeat(2100));
        assert!(reads.pending("other").is_none());
        let retained = reads.pending("chosen").unwrap();
        assert_eq!(retained.turn.response.chars().count(), 2100);
        let second = reads.begin(&source, 1, "next", "done");
        drop(first);
        assert_eq!(reads.pending("chosen").unwrap().turn.request, "next");
        drop(second);
        assert!(reads.pending("chosen").is_none());
    }

    #[tokio::test]
    async fn matching_inflight_reads_share_work_and_the_first_waiter_can_leave() {
        let reads = ChapterReads::default();
        let started = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(Notify::new());
        let load = || {
            let started = started.clone();
            let release = release.clone();
            async move {
                started.fetch_add(1, Ordering::Relaxed);
                release.notified().await;
                Some(Bytes::from_static(b"fixture"))
            }
        };
        let caller = reads.admit().unwrap();
        let other = reads.admit().unwrap();
        let mut first = Box::pin(caller.read(Some([1; 32]), load()));
        let mut second = Box::pin(other.read(Some([1; 32]), load()));
        assert!(poll!(&mut first).is_pending());
        assert!(poll!(&mut second).is_pending());
        assert_eq!(started.load(Ordering::Relaxed), 1);
        drop(first);
        release.notify_waiters();
        assert_eq!(second.await.unwrap(), "fixture");
        let fresh = caller
            .read(Some([1; 32]), async { Some(Bytes::from_static(b"new")) })
            .await;
        assert_eq!(fresh.unwrap(), "new");
    }

    #[tokio::test]
    async fn different_witnesses_and_unwitnessed_requests_do_not_join() {
        let reads = ChapterReads::default();
        let a = reads.admit().unwrap();
        let b = reads.admit().unwrap();
        for pair in [
            (Some([1; 32]), Some([2; 32])),
            (None, None),
            (None, Some([1; 32])),
        ] {
            let mut held = Box::pin(a.read(pair.0, std::future::pending()));
            assert!(poll!(&mut held).is_pending());
            let mut other = Box::pin(b.read(pair.1, async { None }));
            assert_eq!(poll!(&mut other), std::task::Poll::Ready(None));
            drop(held);
            assert!(reads.flights.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn last_cancelled_waiter_releases_work_and_failed_reads_can_retry() {
        let reads = ChapterReads::default();
        let a = reads.admit().unwrap();
        let b = reads.admit().unwrap();
        let marker = Arc::new(());
        let retained = marker.clone();
        let mut first = Box::pin(a.read(Some([1; 32]), async move {
            let _lifetime = retained;
            std::future::pending().await
        }));
        let mut second = Box::pin(b.read(Some([1; 32]), async { panic!("joined read ran twice") }));
        assert!(poll!(&mut first).is_pending());
        assert!(poll!(&mut second).is_pending());
        drop(first);
        assert_eq!(Arc::strong_count(&marker), 2);
        drop(second);
        assert_eq!(Arc::strong_count(&marker), 1);
        assert!(reads.flights.lock().unwrap().is_empty());

        assert!(a.read(Some([1; 32]), async { None }).await.is_none());
        assert_eq!(
            b.read(Some([1; 32]), async { Some(Bytes::from_static(b"next")) })
                .await
                .unwrap(),
            "next"
        );
    }

    #[tokio::test]
    async fn late_waiter_keeps_its_read_without_removing_the_next_flight() {
        let reads = ChapterReads::default();
        let first = reads.admit().unwrap();
        let late = reads.admit().unwrap();
        let next = reads.admit().unwrap();
        let key = Some([1; 32]);
        let (release, released) = tokio::sync::oneshot::channel();
        let mut old = Box::pin(first.read(key, async move { released.await.ok() }));
        let mut delayed = Box::pin(late.read(key, std::future::pending()));
        assert!(poll!(&mut old).is_pending());
        assert!(poll!(&mut delayed).is_pending());
        release.send(Bytes::from_static(b"original")).unwrap();
        assert_eq!(old.await.unwrap(), "original");

        let (release, released) = tokio::sync::oneshot::channel();
        let mut current = Box::pin(next.read(key, async move { released.await.ok() }));
        assert!(poll!(&mut current).is_pending());
        assert_eq!(delayed.await.unwrap(), "original");
        let mut joined = Box::pin(late.read(key, std::future::pending()));
        assert!(poll!(&mut joined).is_pending());
        release.send(Bytes::from_static(b"fresh")).unwrap();
        assert_eq!(current.await.unwrap(), "fresh");
        assert_eq!(joined.await.unwrap(), "fresh");
        assert!(reads.flights.lock().unwrap().is_empty());
    }

    #[test]
    fn admission_is_bounded_and_released_on_drop() {
        let reads = ChapterReads::default();
        let mut admitted: Vec<_> = (0..MAX_READERS).map(|_| reads.admit().unwrap()).collect();
        assert!(reads.admit().is_none());
        admitted.pop();
        assert!(reads.admit().is_some());
    }
}
