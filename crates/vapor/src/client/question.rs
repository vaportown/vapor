// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Carry one live question between the terminal loop and its host.
//! A newer frame cancels a poll, including one on a previous connection.

use super::{DaemonEndpoint, VaporClient, http_request_async_with_auth};
use std::time::Duration;
use tokio::sync::watch;
use vapor_notify::{
    menu::Took,
    question::{Answer, Draft, Form, PATH, Reply, Report},
};

impl VaporClient {
    pub(crate) async fn ask_opencode(
        &self,
        session: &str,
        field: vapor_notify::question::OpenCode,
    ) -> Option<vapor_notify::question::Selection> {
        use vapor_notify::question::{OPENCODE, WAIT_SECS};
        let token = self.reports.session_approval_token(session).await?;
        let body = serde_json::to_vec(&field).ok()?;
        let (status, data) = self
            .v2_send(
                "POST",
                OPENCODE,
                Some(&body),
                Some(&token),
                Duration::from_secs(WAIT_SECS + 5),
            )
            .await
            .ok()?;
        if status != 200 {
            return None;
        }
        serde_json::from_slice(&data).ok()
    }
}

#[derive(Default)]
struct Exchange {
    form: Option<Form>,
    answer: Option<Answer>,
    took: Option<Took>,
    draft: Option<Draft>,
}

#[derive(Clone, Default)]
pub(crate) struct Link(watch::Sender<Exchange>);

impl Link {
    /// Install native hooks only for a launch with a running question
    /// transport. A local approval policy alone has no return channel.
    pub(crate) fn listening(&self) -> bool {
        self.0.receiver_count() > 0
    }

    pub(crate) fn publish(&self, form: Option<Form>, receipt: Option<Took>) {
        self.0.send_modify(|s| {
            s.took = receipt
                .or_else(|| {
                    s.answer.take().map(|a| Took {
                        id: a.id,
                        pressed: false,
                    })
                })
                .or(s.took)
                .or(match (&s.form, &form) {
                    (Some(old), None) => Some(Took {
                        id: old.id,
                        pressed: false,
                    }),
                    _ => None,
                });
            s.form = form;
            s.answer = None;
            s.draft = None;
        });
    }

    /// [queue.person-answers] Return the requested text once. Keep the
    /// same form open for the person's eventual answer.
    pub(crate) fn return_draft(&self, form: Form, draft: Draft) {
        self.0.send_modify(|s| {
            s.form = Some(form);
            s.draft = Some(draft);
        });
    }

    fn take_draft(&self, form: Option<&Form>) -> Option<Draft> {
        let form = form?;
        let mut draft = None;
        self.0.send_if_modified(|s| {
            if s.form.as_ref() == Some(form) {
                draft = s.draft.take();
            }
            false
        });
        draft
    }

    pub(crate) fn take(&self) -> Option<Answer> {
        let mut answer = None;
        self.0.send_if_modified(|s| {
            answer = s.answer.take();
            false
        });
        answer
    }

    pub(crate) fn receive(&self, answer: Answer) {
        self.0.send_modify(|s| {
            if s.form
                .as_ref()
                .is_some_and(|f| f.id == answer.id && f.accepts(&answer.value))
            {
                // Do not offer the same request to a restarted host mid-action.
                s.form = None;
                s.answer = Some(answer);
            }
        });
    }
}

#[cfg(test)]
impl Link {
    /// The question that Home can answer, and the receipt for the last answer.
    pub(crate) fn shown(&self) -> (Option<Form>, Option<Took>) {
        let s = self.0.borrow();
        (s.form.clone(), s.took)
    }
}

// [queue.changed] A withdrawal can reach the daemon after the next form.
#[test]
fn withdrawing_an_unanswered_question_names_the_exact_form() {
    let link = Link::default();
    let show = |id| {
        link.publish(
            Some(Form {
                id,
                original: "Which target?".into(),
                input: vapor_notify::question::Input::Text,
            }),
            None,
        )
    };
    show(1);
    link.publish(None, None);
    show(2);
    let exchange = link.0.borrow();
    assert_eq!(
        exchange.took,
        Some(Took {
            id: 1,
            pressed: false
        })
    );
    assert_eq!(exchange.form.as_ref().unwrap().id, 2);
}

// [queue.person-answers] [queue.changed] A renewal must never repeat
// a reply, even when a withdrawal or replacement interrupts it.
#[test]
fn a_question_only_returns_the_requested_draft_once() {
    let link = Link::default();
    let form = Form {
        id: 7,
        original: "Which size?".into(),
        input: vapor_notify::question::Input::WithDraft {
            labels: vec!["Small".into()],
            room: (6, 70),
        },
    };
    let next = Form {
        id: 8,
        ..form.clone()
    };
    let draft = Draft {
        issued_ms: 5,
        text: "North".into(),
    };
    link.return_draft(form.clone(), draft.clone());
    assert!(link.take_draft(Some(&next)).is_none());
    assert!(link.take_draft(Some(&form)) == Some(draft.clone()));
    assert!(link.take_draft(Some(&form)).is_none());
    link.return_draft(form, draft);
    link.publish(Some(next.clone()), None);
    assert!(link.take_draft(Some(&next)).is_none());
}

pub(super) fn watch(
    client: VaporClient,
    endpoint: DaemonEndpoint,
    session: String,
    instance: String,
    link: Link,
) -> impl Future<Output = ()> {
    let mut rx = link.0.subscribe();
    async move {
        let mut listed = false;
        loop {
            let (form, took, waiting) = {
                let s = rx.borrow_and_update();
                // [queue.changed] A receipt needs an immediate reply. If we
                // also offer the next form, the host waits for an answer.
                // Cancelling that poll would then resend the old receipt
                // as a withdrawal of the new form, which the host rejects.
                let form = if s.took.is_some() {
                    None
                } else {
                    s.form.clone()
                };
                (form, s.took, s.answer.is_some())
            };
            if waiting || (!listed && form.is_none() && took.is_none()) {
                if rx.changed().await.is_err() {
                    return;
                }
                continue;
            }
            let report = Report {
                session_id: session.clone(),
                instance: instance.clone(),
                draft: link.take_draft(form.as_ref()),
                form,
                took,
            };
            listed |= report.form.is_some();
            let generation = client.reports.wrapper_generation();
            let request = async {
                let token = client.reports.session_approval_token(&session).await?;
                let body = serde_json::to_vec(&report).ok()?;
                let response = http_request_async_with_auth(
                    &endpoint,
                    "POST",
                    PATH,
                    Some(&body),
                    Some(&token),
                    Duration::from_secs(1),
                    Duration::from_secs(25),
                )
                .await
                .ok()?;
                if response.status == 404 {
                    return Some(Err(Duration::from_secs(60)));
                }
                if response.status != 200 {
                    return None;
                }
                serde_json::from_slice::<Reply>(&response.body).ok().map(Ok)
            };
            let result = tokio::select! {
                biased;
                _=rx.changed()=>continue,
                reply=request=>reply,
            };
            match result {
                Some(Ok(reply)) => {
                    listed = report.form.is_some() && reply.answer.is_none();
                    if took.is_some() {
                        link.0.send_if_modified(|s| {
                            if took == s.took {
                                s.took = None
                            }
                            false
                        });
                    }
                    if let Some(answer) = reply.answer {
                        link.receive(answer);
                    }
                }
                error => {
                    let wait = error
                        .and_then(Result::err)
                        .unwrap_or(Duration::from_secs(1));
                    tokio::select! {
                        _=rx.changed()=>{},
                        _=client.reports.wait_for_wrapper(generation,wait)=>{},
                    }
                }
            }
        }
    }
}
