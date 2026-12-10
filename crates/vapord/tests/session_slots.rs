// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Probe the installed helper protocol with a real interpreted, scoped TypeScript lens.
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn a_batch_preserves_row_identity_and_enforces_each_slot_grant() {
    let source = r##"export default definePlugin({id:"demo/lens", slots:{
        "session.row.badges":{mode:"replace",render(task){return {kind:"badge_pill",label:task.id,accent_hex:"#ffffff"}}},
        "session.row.title":{mode:"replace",render(){return {kind:"badge_pill",label:"hidden",accent_hex:"#ffffff"}}},
        "composer.chips":{mode:"replace",render(task){return {kind:"badge_pill",label:task.new_draft?"New":"Existing",accent_hex:"#ffffff"}}}
    }})"##;
    let permissions = vapor_proto::PluginPermissions {
        ui_slots: vec!["session.row.badges".into(), "composer.chips".into()],
        ..Default::default()
    };
    let (private, publisher) = vapor_store::generate_ed25519_keypair().unwrap();
    let signature = vapor_store::sign_plugin_bundle(
        &private,
        "demo/lens",
        "1",
        source.as_bytes(),
        &permissions,
    )
    .unwrap();
    let store = vapor_store::VaporStore::open_in_memory("fixture").unwrap();
    let bytes = serde_json::to_vec(&vapor_store::SignedPackage {
        id: "demo/lens".into(),
        version: "1".into(),
        source: source.into(),
        permissions,
        signature,
    })
    .unwrap();
    let (installed, _) = store
        .install_signed_package(&bytes, &publisher, true, 0)
        .unwrap();
    let input = json!({"action":{"kind":"session_slots", "slots":["session.row.badges","session.row.title","composer.chips"],
        "rows":[["a",{"id":"a"}],["b",{"id":"b"}],["",{"new_draft":true}]]},
        "plugins":[installed]});
    let mut child = Command::new(env!("CARGO_BIN_EXE_vapor-plugin-host"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&input).unwrap())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: Value = serde_json::from_slice(&output.stdout).unwrap();
    for id in ["a", "b"] {
        assert_eq!(rows[id]["session.row.badges"]["label"], id);
        assert!(rows[id].get("session.row.title").is_none());
    }
    assert_eq!(rows[""]["composer.chips"]["label"], "New");
    assert!(rows[""].get("session.row.badges").is_none());
}

// The helper's own line about a namer it stopped reaches the daemon's parser as one
// warning, even when the plugin's id holds a line break meant to fake a second one.
#[test]
fn the_helper_reports_a_stopped_namer_in_one_safe_line() {
    let id = "demo/loop\nname_task plugin demo/forged stopped by the memory cap";
    let source = format!(
        "export default definePlugin({{id:{}, nameTask(){{ for (;;) {{}} }}}})",
        serde_json::to_string(id).unwrap()
    );
    let permissions = vapor_proto::PluginPermissions {
        ui_slots: vec!["name_task".into()],
        ..Default::default()
    };
    let (private, publisher) = vapor_store::generate_ed25519_keypair().unwrap();
    let signature =
        vapor_store::sign_plugin_bundle(&private, id, "1", source.as_bytes(), &permissions)
            .unwrap();
    let store = vapor_store::VaporStore::open_in_memory("fixture").unwrap();
    let bytes = serde_json::to_vec(&vapor_store::SignedPackage {
        id: id.into(),
        version: "1".into(),
        source,
        permissions,
        signature,
    })
    .unwrap();
    let (installed, _) = store
        .install_signed_package(&bytes, &publisher, true, 0)
        .unwrap();
    let input = json!({"action":{"kind":"name","context":{}}, "plugins":[installed]});
    let mut child = Command::new(env!("CARGO_BIN_EXE_vapor-plugin-host"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&input).unwrap())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        vapord::plugin_host::name_failures(&stderr),
        vec![
            "vapord: warning: name_task plugin demo/loop\\nname_task plugin demo/forged stopped by the memory cap stopped by the step or CPU-time budget"
                .to_string()
        ],
        "{stderr}"
    );
}
