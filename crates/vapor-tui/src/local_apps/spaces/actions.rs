// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};

fn request_id() -> Result<String, String> {
    let mut id = [0; 16];
    SystemRandom::new()
        .fill(&mut id)
        .map_err(|_| "Could not prepare this change.")?;
    id[6] = id[6] & 15 | 64;
    id[8] = id[8] & 63 | 128;
    let s = format!("{:032x}", u128::from_be_bytes(id));
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &s[..8],
        &s[8..12],
        &s[12..16],
        &s[16..20],
        &s[20..]
    ))
}

// spec[impl shared-space.post.address]
pub(in crate::local_apps) fn address(s: &str) -> Option<(String, String)> {
    let (space, item) = s.strip_prefix("vapor://spaces/")?.split_once("/items/")?;
    (wire::uuid(space) && wire::uuid(item)).then(|| (space.into(), item.into()))
}

pub(super) fn content(v: &AppValues) -> Vec<String> {
    [
        ("Title", &v.title),
        ("Note", &v.note),
        ("Link", &v.url),
        ("Date", &v.date),
        ("Tag", &v.tag),
    ]
    .into_iter()
    .filter(|(_, s)| !s.is_empty())
    .map(|(label, s)| format!("{label}  {s}"))
    .collect()
}

impl Spaces {
    fn edit(&mut self, action: Action, fields: Vec<(&'static str, String)>, hint: &'static str) {
        let mut form = Form {
            purpose: Purpose::Add,
            focus: 0,
            cursor: 0,
            fields: fields
                .into_iter()
                .map(|(name, value)| (name, Input::Text(value)))
                .collect(),
        };
        form.select(0);
        self.editor = Some(Editor { action, form, hint });
    }

    pub(super) fn activate(
        &mut self,
        action: Action,
        library: &[LocalApp],
    ) -> Result<Option<Operation>, String> {
        use Action::*;
        let mut change: Option<(&str, Value, Vec<String>)> = None;
        let Some(index) = &self.index else {
            return Ok(Some(self.reload()));
        };
        match action {
            Open(id) => return Ok(Some(Operation::Space(Job::Load(id, None)))),
            Read(post) => {
                let space = self
                    .detail
                    .as_ref()
                    .ok_or("Open a space first.")?
                    .id
                    .clone();
                return Ok(Some(Operation::Space(Job::Load(space, Some(post)))));
            }
            Go(panel) => self.go(panel),
            // spec[impl shared-space.copy.empty]
            CopySetup => {
                let name = self.detail.take().ok_or("Open a space first.")?.name;
                self.go(Panel::Home);
                self.edit(New,vec![("Space name",name),("Your name",String::new())],
                    "Start alone with no posts or invitations. Choose an app after creating the space.");
            }
            New => self.edit(
                New,
                vec![("Space name", String::new()), ("Your name", String::new())],
                "Choose a name members will see. You start alone.",
            ),
            Address => self.edit(
                Address,
                vec![("Post address", String::new())],
                "Paste a vapor://spaces/ address. Only members can open a post.",
            ),
            Join(i) => self.edit(
                Join(i),
                vec![("Your name", String::new())],
                "Choose the name members will see.",
            ),
            Decline(i) => {
                let invite = &index.invites[i];
                change = Some((
                    "Decline invitation",
                    json!({"action":"decline","spaceId":invite.space_id,"inviteId":invite.id}),
                    vec![invite.name.clone(), invite.space_id.clone()],
                ));
            }
            Invite => self.edit(
                Invite,
                vec![("Invitation code", String::new())],
                "Ask the person for the code on their Spaces screen.",
            ),
            Add | Edit | Copy(..) => {
                let v = match action {
                    Edit => self.post().ok_or("Open a post first.")?.fields(),
                    Copy(i, j) => library[i].items[j].values.clone(),
                    _ => AppValues::default(),
                };
                self.edit(
                    action,
                    vec![
                        ("Title", v.title),
                        ("Note", v.note),
                        ("Link", v.url),
                        ("Date", v.date),
                        ("Tag", v.tag),
                    ],
                    "Only the title is required. Remove anything you want to keep private.",
                );
            }
            Offer(i) => return Ok(Some(Operation::Space(Job::Offer(library[i].id.clone())))),
            _ => {
                let d = self.detail.as_ref().ok_or("Open a space first.")?;
                let decision = match action {
                    View(i) => {
                        if let Some(i) = i {
                            self.views.insert(d.key(), library[i].id.clone());
                        } else {
                            self.views.remove(&d.key());
                        }
                        self.go(Panel::Feed);
                        return Ok(None);
                    }
                    Install(i) => {
                        return Ok(Some(Operation::Space(Job::Open(
                            d.offers[i].package.clone(),
                        ))));
                    }
                    Delete => {
                        let p = self.post().ok_or("Open a post first.")?;
                        let mut lines = vec![format!(
                            "By {} · {} · revision {}",
                            p.author_label, p.author, p.revision
                        )];
                        lines.extend(content(&p.fields()));
                        (
                            "Delete post",
                            json!({"action":"delete","itemId":p.id,"revision":p.revision}),
                            lines,
                        )
                    }
                    Revoke(i) => {
                        let invite = &d.invites[i];
                        (
                            "Revoke invitation",
                            json!({"action":"revoke","inviteId":invite.id}),
                            vec![invite.code.clone().unwrap_or_default(), invite.id.clone()],
                        )
                    }
                    Remove(i) | Transfer(i) => {
                        let member = &d.members[i];
                        let (name, kind) = if action == Remove(i) {
                            ("Remove member", "remove")
                        } else {
                            ("Offer ownership", "transfer")
                        };
                        (
                            name,
                            json!({"action":kind,"memberId":member.id}),
                            vec![member.label.clone(), member.id.clone()],
                        )
                    }
                    CancelTransfer => (
                        "Cancel ownership offer",
                        json!({"action":"cancelTransfer"}),
                        vec![d.transfer_to.clone().unwrap_or_default()],
                    ),
                    AcceptTransfer => (
                        "Become the owner",
                        json!({"action":"acceptTransfer"}),
                        vec![],
                    ),
                    Leave if d.archived && d.members.len() == 1 => (
                        "Leave and delete space",
                        json!({"action":"leave"}),
                        vec!["You are the last member. Leaving permanently deletes this space, its posts, and shared designs.".into()],
                    ),
                    Leave => (
                        "Leave space",
                        json!({"action":"leave"}),
                        vec!["You will lose access. Your posts stay in the space.".into()],
                    ),
                    Archive => (
                        "Archive space",
                        json!({"action":"archive"}),
                        vec![
                            "Archiving is permanent. Members can only read the space or leave."
                                .into(),
                        ],
                    ),
                    _ => unreachable!(),
                };
                change = Some(decision);
            }
        }
        if let Some((title, command, lines)) = change {
            self.confirm(title, command, lines)?;
        }
        Ok(None)
    }

    pub(super) fn finish(&mut self) -> Result<Option<Operation>, String> {
        use Action::*;
        let editor = self.editor.as_ref().expect("active form");
        let value = |i| editor.form.text(i).trim();
        if value(0).is_empty() {
            return Err("Fill in the first field.".into());
        }
        let index = self.index.as_ref().ok_or("Refresh Spaces.")?;
        let (title, command, lines) = match editor.action {
            Address => {
                let (id, post) = address(value(0)).ok_or("Paste the full post address.")?;
                return Ok(Some(Operation::Space(Job::Load(id, Some(post)))));
            }
            New => {
                if value(1).is_empty() {
                    return Err("Choose the name members will see.".into());
                }
                (
                    "Create space",
                    json!({"action":"create","name":value(0),"label":value(1)}),
                    vec![
                        value(0).into(),
                        format!("You  {}", value(1)),
                        "Only you belong to this space until someone accepts an invitation.".into(),
                    ],
                )
            }
            Join(i) => {
                let invite = &index.invites[i];
                (
                    "Join space",
                    json!({"action":"accept","inviteId":invite.id,"spaceId":invite.space_id,"label":value(0)}),
                    vec![
                        invite.name.clone(),
                        invite.space_id.clone(),
                        format!("Members will see you as {}.", value(0)),
                    ],
                )
            }
            Invite => {
                if !wire::code(value(0)) || index.code == value(0) {
                    return Err("Enter another person’s code from Spaces.".into());
                }
                (
                    "Invite to space",
                    json!({"action":"invite","recipient":value(0)}),
                    vec![
                        value(0).into(),
                        "If they join, they can read earlier posts and share new ones.".into(),
                    ],
                )
            }
            Add | Edit | Copy(..) => {
                let fields = AppValues {
                    title: value(0).into(),
                    note: value(1).into(),
                    url: value(2).into(),
                    date: value(3).into(),
                    tag: value(4).into(),
                };
                if editor.action == Edit {
                    let p = self.post().ok_or("Open a post first.")?;
                    (
                        "Replace post",
                        json!({"action":"edit","itemId":p.id,"revision":p.revision,"fields":fields}),
                        content(&fields),
                    )
                } else {
                    (
                        "Publish post",
                        json!({"action":"add","fields":fields}),
                        content(&fields),
                    )
                }
            }
            _ => unreachable!(),
        };
        self.confirm(title, command, lines)?;
        Ok(None)
    }

    // spec[impl shared-space.membership]
    // spec[impl shared-space.post.preview]
    pub(super) fn confirm(
        &mut self,
        title: &str,
        mut command: Value,
        lines: Vec<String>,
    ) -> Result<(), String> {
        let index = self.index.as_ref().ok_or("Refresh Spaces.")?;
        command["code"] = json!(index.code);
        command["requestId"] = json!(request_id()?);
        let mut preview = vec![title.into()];
        if let Some(d) = &self.detail {
            command["spaceId"] = json!(d.id);
            command["generation"] = json!(d.generation);
            command["audience"] = json!(d.audience);
            command["reviewedAtMs"] = json!(d.now_ms);
            preview.push(format!("Space  {} · {}", d.name, d.id));
            let me = d
                .members
                .iter()
                .find(|m| m.id == d.me)
                .ok_or("Refresh Spaces.")?;
            preview.push(format!("You  {} · {}", me.label, me.id));
            preview.push(
                "Vapor and current and future members can read shared posts and designs.".into(),
            );
            preview.push("Members".into());
            preview.extend(
                d.members
                    .iter()
                    .map(|m| format!("{} · {} · {}", m.label, m.role, m.id)),
            );
            if let Some(id) = command["itemId"].as_str() {
                preview.push(format!("Post  {id} · revision {}", command["revision"]));
                if command["action"] == "edit"
                    && let Some(post) = self.post()
                {
                    preview.push("Saved post".into());
                    preview.extend(content(&post.fields()));
                    preview.push("Your replacement".into());
                }
            }
        }
        preview.push(String::new());
        preview.extend(lines);
        self.review = Some(Review {
            title: title.into(),
            command,
            lines: preview,
            sign: None,
            uncertain: false,
        });
        self.scroll = 0;
        Ok(())
    }
}
