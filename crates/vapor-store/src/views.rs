// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A view and its small feed entry change in the same transaction.

use crate::{VaporStore, sqlite_ffi::SqliteConn};
use vapor_proto::views::{Card, Subject, View};

fn read(db: &SqliteConn, subject: &Subject) -> Result<View, String> {
    let rows = db.query(
        "SELECT state FROM home_views WHERE subject=?1",
        &[subject.key().into()],
    )?;
    match rows.first() {
        None => Ok(View::default()),
        Some(r) => serde_json::from_str(&r.get_string(0))
            .map_err(|_| "Vapor could not read this view.".into()),
    }
}

impl VaporStore {
    pub fn view(&self, subject: &Subject) -> Result<View, String> {
        self.read(|conn| read(conn, subject))
    }

    pub fn view_cards(&self) -> Result<Vec<Card>, String> {
        let rows = self.read(|conn| {
            conn.query(
                "SELECT preview FROM home_views WHERE preview IS NOT NULL ORDER BY subject",
                &[],
            )
        })?;
        Ok(rows
            .into_iter()
            .filter_map(|r| serde_json::from_str(&r.get_string(0)).ok())
            .collect())
    }

    pub fn change_view(
        &self,
        subject: &Subject,
        change: impl FnOnce(&mut View) -> Result<(), String>,
    ) -> Result<View, String> {
        self.write_tx(|db| {
            let mut current = read(db, subject)?;
            let empty = current.active.is_none() && current.offered.is_none();
            let before = current.revision;
            change(&mut current)?;
            if before == current.revision {
                return Ok(current);
            }
            let card = current.card(subject.clone());
            if empty && card.is_some() {
                let full = "SELECT 1 FROM home_views WHERE preview IS NOT NULL LIMIT 1 OFFSET 127";
                if !db.query(full, &[])?.is_empty() {
                    return Err("Remove a view or decline a proposal before adding another.".into());
                }
            }
            let encode = |e: serde_json::Error| e.to_string();
            let json = serde_json::to_string(&current).map_err(encode)?;
            let preview = card
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(encode)?
                .unwrap_or_default();
            db.execute(
                "INSERT OR REPLACE INTO home_views(subject,state,preview)
                 VALUES(?1,?2,NULLIF(?3,''))",
                &[subject.key().into(), json.into(), preview.into()],
            )?;
            Ok(current)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::views::{Document, Edit, Layout, Row, Submission};

    fn sample(base: u64, publish: bool) -> Submission {
        Submission {
            base,
            publish,
            document: Document {
                version: 1,
                title: "Sizes".into(),
                result: "First".into(),
                layout: Layout::Compare {
                    unit: "KiB".into(),
                    above: 200,
                },
                rows: vec![Row {
                    id: "guide".into(),
                    label: "Guide".into(),
                    current: Some(228),
                    previous: None,
                    note: String::new(),
                }],
            },
        }
    }

    #[test]
    fn a_view_survives_reopening_and_delayed_writes_cannot_replace_edits() {
        // [screen.guard]
        let dir = crate::TestDir::new("view-reopen");
        let path = dir.join("db");
        let subject = Subject::Session("a".into());
        let first = VaporStore::open(&path, "here").unwrap();
        let propose = |v: &mut View| v.submit("a", sample(0, false), 10);
        let pending = first.change_view(&subject, propose).unwrap();
        assert!(pending.active.is_none());
        assert_eq!(first.change_view(&subject, propose).unwrap(), pending);
        assert!(
            first
                .view(&Subject::Mission("a".into()))
                .unwrap()
                .offered
                .is_none()
        );
        first
            .change_view(&subject, |v| v.edit(1, Edit::Accept))
            .unwrap();
        drop(first);
        let db = VaporStore::open(&path, "here").unwrap();
        let edit = db
            .change_view(&subject, |v| {
                let mut prefs = v.prefs.clone();
                prefs.above = Some(240);
                prefs.kept.insert("guide".into());
                v.edit(2, Edit::Set(prefs))
            })
            .unwrap();
        assert!(
            db.change_view(&subject, |v| v.submit("a", sample(2, true), 12))
                .is_err()
        );
        assert!(
            db.change_view(&subject, |v| v.submit("b", sample(3, true), 12))
                .is_err()
        );
        assert_eq!(db.view(&subject).unwrap(), edit);
        assert_eq!(
            db.view_cards().unwrap(),
            [edit.card(subject.clone()).unwrap()]
        );
        let mut next = sample(3, true);
        next.document.result = "Second".into();
        next.document.rows[0].current = None;
        db.change_view(&subject, |v| v.submit("a", next, 13))
            .unwrap();
        assert_eq!(
            db.view_cards().unwrap()[0].finding,
            "0 >240 KiB · 1 missing"
        );
        let undo = db.change_view(&subject, |v| v.edit(4, Edit::Undo)).unwrap();
        assert_eq!(undo.prefs.above, Some(200));
        assert_eq!(undo.active.unwrap().document.result, "Second");
        db.change_view(&subject, |v| v.edit(5, Edit::Remove))
            .unwrap();
        assert!(db.view_cards().unwrap().is_empty());
        assert!(db.change_view(&subject, propose).is_err());
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;
    use vapor_proto::views::{Document, Edit, Layout, MAX_VALUE, Row, Submission};

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]
        #[test]
        fn malformed_and_stale_documents_leave_the_previous_revision_intact(
            bytes in proptest::collection::vec(any::<u8>(),0..512),
            label in ".{0,70}", current in proptest::option::of(any::<u32>()),
            stale in 0u64..100,
        ){
            let _=serde_json::from_slice::<Submission>(&bytes);
            let doc=Document{
                version:1,title:"Weight".into(),layout:Layout::Compare{above:0,unit:"KiB".into()},result:"Build 1".into(),
                rows:vec![Row{id:"guide".into(),label,previous:None,current,note:String::new()}],
            };
            let mut view=View::default();
            let result=view.submit("writer",Submission{document:doc.clone(),base:0,publish:false},0);
            if result.is_ok(){
                prop_assert!(current.is_none_or(|n|n<=MAX_VALUE));
                let encoded=serde_json::to_vec(&doc).unwrap();
                prop_assert_eq!(serde_json::from_slice::<Document>(&encoded).unwrap(),doc.clone());
                view.edit(1,Edit::Accept).unwrap();
                let projection=doc.project(&view.prefs);
                prop_assert_eq!(projection.missing,usize::from(current.is_none()));
                prop_assert_eq!(projection.over,usize::from(current.is_some_and(|n|n>0)));
                let before=view.clone();
                let reissued=Submission{base:stale,document:doc,publish:true};
                if stale!=2{
                    prop_assert!(view.submit("writer",reissued,2).is_err());
                    prop_assert_eq!(view,before);
                }
            }else{
                prop_assert_eq!(view,View::default());
            }
        }
    }
}
