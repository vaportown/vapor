// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Carry one live question between the terminal loop and its host.
//! A newer frame cancels a poll, including one on a previous connection.

use super::{DaemonEndpoint, VaporClient, http_request_async_with_auth};
use std::time::Duration;
use tokio::sync::watch;
use vapor_notify::{
    menu::Took,
    question::{Answer, Draft, Form, Input, PATH, Reply, Report},
};

impl VaporClient {
    pub(crate) async fn ask_opencode(
        &self,
        session: &str,
        field: vapor_notify::question::OpenCode,
    ) -> Option<vapor_notify::question::Selection> {
        use vapor_notify::question::{OPENCODE, WAIT_SECS, WITH_TEXT};
        let token = self.reports.session_approval_token(session).await?;
        let body = serde_json::to_vec(&field).ok()?;
        let (status, data) = self
            .v2_send(
                "POST",
                &format!("{OPENCODE}?{WITH_TEXT}"),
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

    pub(crate) fn take_draft(&self, form: Option<&Form>) -> Option<Draft> {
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

// [queue.first] A running daemon may reject a new input before
// offering it. Retry the display once with the same prompt, ID and
// buttons. Receipts always travel alone and are never retried here.
fn older_form(status: u16, report: &mut Report) -> bool {
    if status != 400 || report.took.is_some() || report.draft.is_some() {
        return false;
    }
    let Some(form) = &mut report.form else {
        return false;
    };
    if !form.valid() {
        return false;
    }
    form.input = match &mut form.input {
        Input::Native { many: true, .. } => Input::Preview,
        Input::Native { labels, .. } | Input::Menu { labels, .. } => {
            Input::Choices(std::mem::take(labels))
        }
        _ => return false,
    };
    true
}

#[test]
fn an_older_daemon_can_show_the_page_without_retrying_answers() {
    let mut report = Report {
        session_id: "s1".into(),
        instance: "0123456789abcdef0123456789abcdef".into(),
        form: Some(Form {
            id: 2,
            original: "Which platform?".into(),
            input: Input::Native {
                labels: vec!["Mac".into(), "Phone".into()],
                many: true,
                write: vapor_notify::question::WriteIn::Draft,
            },
        }),
        took: None,
        draft: None,
    };
    for status in [200, 403, 404, 409, 500] {
        assert!(!older_form(status, &mut report));
    }
    report.took = Some(Took {
        id: 1,
        pressed: true,
    });
    assert!(!older_form(400, &mut report));
    report.took = None;
    report.draft = Some(Draft {
        issued_ms: 4,
        text: "North".into(),
        picks: vec![],
    });
    assert!(!older_form(400, &mut report));
    report.draft = None;
    assert!(older_form(400, &mut report));
    assert!(!older_form(400, &mut report));
    let shown = report.form.as_ref().unwrap();
    assert_eq!(shown.id, 2);
    assert_eq!(shown.original, "Which platform?");
    assert!(shown.input == Input::Preview);
    let labels = vec!["Mac".into(), "Phone".into()];
    report.form.as_mut().unwrap().input = Input::Native {
        labels: labels.clone(),
        many: false,
        write: vapor_notify::question::WriteIn::Draft,
    };
    assert!(!older_form(409, &mut report));
    assert!(older_form(400, &mut report));
    assert!(!older_form(400, &mut report));
    let shown = report.form.as_ref().unwrap();
    assert!(shown.input == Input::Choices(labels));
    assert_eq!(shown.id, 2);
    assert_eq!(shown.original, "Which platform?");
    for input in [
        Input::Reveal,
        Input::Text,
        Input::Choices(vec!["Mac".into()]),
    ] {
        report.form.as_mut().unwrap().input = input;
        assert!(!older_form(400, &mut report));
    }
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
        picks: vec![],
    };
    link.return_draft(form.clone(), draft.clone());
    assert!(link.take_draft(Some(&next)).is_none());
    assert!(link.take_draft(Some(&form)) == Some(draft.clone()));
    assert!(link.take_draft(Some(&form)).is_none());
    link.return_draft(form, draft);
    link.publish(Some(next.clone()), None);
    assert!(link.take_draft(Some(&next)).is_none());
}

#[test]
fn a_rejected_menu_can_offer_the_same_buttons_once_to_an_older_daemon() {
    let labels = vec!["Choose option 1".into(), "Next option".into()];
    let mut report = Report {
        session_id: "s1".into(),
        instance: "0123456789abcdef0123456789abcdef".into(),
        form: Some(Form {
            id: 2,
            original: "Which color?".into(),
            input: Input::Menu {
                labels: labels.clone(),
                answers: 1,
            },
        }),
        draft: None,
        took: None,
    };
    for status in [200, 403, 404, 409, 500] {
        assert!(!older_form(status, &mut report));
    }
    report.took = Some(Took {
        id: 1,
        pressed: true,
    });
    assert!(!older_form(400, &mut report));
    report.took = None;
    report.draft = Some(Draft {
        issued_ms: 1,
        text: "Unsent".into(),
        picks: vec![],
    });
    assert!(!older_form(400, &mut report));
    report.draft = None;
    assert!(older_form(400, &mut report));
    assert!(!older_form(400, &mut report));
    let form = report.form.unwrap();
    assert_eq!(form.id, 2);
    assert!(form.input == Input::Choices(labels));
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
            let mut report = Report {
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
                let response = loop {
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
                    if !older_form(response.status, &mut report) {
                        break response;
                    }
                };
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
