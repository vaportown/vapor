// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Compare warmed upload previews on the same machine and SQLite build.
//! Run with cargo run --locked -p vapor-store --example sync_preview.
//! This uses an in-memory store and never contacts a relay.

use serde_json::json;
use std::time::Instant;
use vapor_proto::ForumQuestionAudience;
use vapor_store::VaporStore;
use vapor_store::replication::UploadKind::{Forum, Plugins, Sessions};

fn main() -> Result<(), String> {
    println!("queued edits   median preview (μs)");
    for groups in [0, 4, 20, 100, 500] {
        let db = VaporStore::open_in_memory("writer")?;
        db.bind_sync_account("https://relay.invalid", "example")?;
        for i in 0..groups {
            let id = format!("item-{i}");
            let (_, post) = db.forum_post("demo", None, "Title", "writer", "Body", 1)?;
            for (kind, key) in [("forum_post", &post.id), ("account", &id), ("session", &id)] {
                db.patch_record_facet(kind, key, "sample", &json!({"mark":true}), 1000)?;
            }
            db.forum_ask_question(
                "demo",
                ForumQuestionAudience::Owner,
                "writer",
                "Question",
                1,
            )?;
        }
        let before = db.sync_upload_preview()?;
        let preview =
            db.set_sync_uploads(&before.revision, &[Forum, Sessions, Plugins], &[Forum])?;
        let queued = db.outbox_len()?;
        for group in &preview.categories {
            assert_eq!(group.queued, group.approved);
        }
        assert_eq!(queued, 6 * groups);
        assert_eq!(preview.unclassified, 0);

        let mut samples = [0; 11];
        for sample in &mut samples {
            let start = Instant::now();
            let observed = db.sync_upload_preview()?;
            *sample = start.elapsed().as_micros();
            assert_eq!(observed, preview);
        }
        samples.sort_unstable();
        println!("{queued:>12}   {:>19}", samples[samples.len() / 2]);
    }
    Ok(())
}
