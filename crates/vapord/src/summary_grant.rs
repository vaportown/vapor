// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A client that writes a summary can take seconds to start. The login, the turn, or the
//! person's permission can change in that time, so the client gets the turn only after a
//! reservation that was made when it was ready.

use std::future::Future;
use std::sync::mpsc::{SyncSender, sync_channel};
use tokio::sync::oneshot;
use vapor_store::summaries::digest::Reserved;

/// Preparing the reservation does not spend anything. The worker that owns
/// the live client is the only place the database write can run.
pub(crate) type Reservation<T = Reserved> = Box<dyn FnOnce() -> Result<T, &'static str> + Send>;

pub(crate) struct BeforeInput<'a> {
    ready: oneshot::Sender<SyncSender<Reservation>>,
    permission: &'a mut Result<(), &'static str>,
}

impl vapor_providers::digest::Authorization for BeforeInput<'_> {
    fn grant(self, live: impl FnOnce() -> bool) -> bool {
        let (send, receive) = sync_channel(1);
        if self.ready.send(send).is_err() {
            return false;
        }
        let Ok(reserve) = receive.recv_timeout(std::time::Duration::from_secs(45)) else {
            return false;
        };
        if !live() {
            return false;
        }
        *self.permission = reserve().and_then(granted);
        self.permission.is_ok()
    }
}

pub(crate) fn granted(reservation: Reserved) -> Result<(), &'static str> {
    match reservation {
        Reserved::Granted => Ok(()),
        Reserved::Refused(reason) => Err(reason),
    }
}

/// Only the live client can request the grant. Neither a failed handshake nor an expired
/// worker can commit it. Always join a refused client before the caller returns the lease
/// to the pool.
pub(crate) async fn call<T: Send + 'static>(
    prepare: impl Future<Output = Result<Reservation, &'static str>>,
    start: impl FnOnce(BeforeInput<'_>) -> Result<T, &'static str> + Send + 'static,
) -> Result<T, &'static str> {
    let (ready, live) = oneshot::channel();
    let worker = crate::blocking::run(move || {
        let mut permission = Err("capacity");
        let outcome = start(BeforeInput {
            ready,
            permission: &mut permission,
        });
        permission?;
        outcome
    });
    let result = async {
        let send = live.await.map_err(|_| "capacity")?;
        send.try_send(prepare.await?).map_err(|_| "capacity")
    }
    .await;
    let outcome = worker.await;
    result?;
    outcome.map_err(|_| "usage")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;
    use tokio::{sync::Notify, time::timeout};
    use vapor_providers::digest::Authorization;

    #[tokio::test]
    async fn a_ready_client_needs_a_fresh_reservation_before_any_input() {
        timeout(Duration::from_secs(5), exercise_grant())
            .await
            .unwrap();
    }

    async fn exercise_grant() {
        for withdraw in [true, false] {
            // 1: the client is ready, 2: the reservation is prepared, 3: the turn is sent,
            // 4: it is refused.
            let progress = Arc::new(AtomicUsize::new(0));
            let worker = progress.clone();
            let prepare = async {
                assert_eq!(progress.swap(2, Ordering::SeqCst), 1);
                Ok(Box::new(move || {
                    Ok(if withdraw {
                        Reserved::Refused("withdrawn")
                    } else {
                        Reserved::Granted
                    })
                }) as Reservation)
            };
            let result = call(prepare, move |permission| {
                worker.store(1, Ordering::SeqCst);
                let send = permission.grant(|| true);
                assert_eq!(worker.swap(if send { 3 } else { 4 }, Ordering::SeqCst), 2);
                send.then_some(1).ok_or("no input")
            })
            .await;
            assert_eq!(result, if withdraw { Err("withdrawn") } else { Ok(1) });
            assert_eq!(
                progress.load(Ordering::SeqCst),
                if withdraw { 4 } else { 3 }
            );
        }
        let failed = call(
            async { panic!("a failed handshake cannot reserve a turn") },
            |_| Err::<(), _>("startup"),
        )
        .await;
        assert_eq!(failed, Err("capacity"));
        let stale = call(
            async {
                let reserve: Reservation =
                    Box::new(|| panic!("late client output cannot consume fuel"));
                Ok(reserve)
            },
            |permission| {
                assert!(!permission.grant(|| false));
                Ok(())
            },
        )
        .await;
        assert_eq!(stale, Err("capacity"));
    }

    #[tokio::test]
    async fn dropping_during_a_check_releases_the_client_without_sending() {
        let (exited, done) = oneshot::channel();
        let waiting = Notify::new();
        let test = async {
            {
                let job = call(
                    async {
                        waiting.notify_one();
                        std::future::pending().await
                    },
                    move |permission| {
                        let _ = exited.send(permission.grant(|| true));
                        Ok(())
                    },
                );
                tokio::select! {
                    _ = waiting.notified() => {}
                    _ = job => panic!("client advanced without a reservation"),
                }
            }
            assert!(!done.await.unwrap());
        };
        timeout(Duration::from_secs(5), test).await.unwrap();
    }
}
