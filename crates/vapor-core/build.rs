// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "blood")]
    build_policy();
}

#[cfg(feature = "blood")]
fn build_policy() {
    use std::{env, fs, path::PathBuf, process::Command};

    // Cargo can reuse this executable across checkouts. Resolve both
    // inputs and change tracking relative to the crate being built.
    let source = PathBuf::from("../../blood/policy");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let header = out.join("vapor_policy.h");
    println!("cargo:rerun-if-changed={}", source.display());
    let workspace = source.parent().expect("policy workspace");
    for file in ["workspace.blood", "package.lock", "surfaces/package.blood"] {
        println!("cargo:rerun-if-changed={}", workspace.join(file).display());
    }
    println!("cargo:rerun-if-env-changed=BLOOD");
    let compiler = env::var_os("BLOOD").unwrap_or_else(|| "blood".into());
    let status = Command::new(compiler)
        .current_dir(&source)
        .env("BLOOD_TOOLCHAIN_AUTO", "0")
        .env("BLOOD_OFFLINE", "1")
        .env("BLOOD_CPU", "none")
        .args([
            "--frozen",
            "build",
            "vaporpolicy",
            "--release",
            "--emit",
            "staticlib",
        ])
        .args([
            "--rt-prefix",
            "vaporpolicy_rt",
            "--target",
            &env::var("TARGET").unwrap(),
        ])
        .arg("--emit-header")
        .arg(&header)
        .arg("-o")
        .arg(out.join("libvapor_policy.a"))
        .status()
        .expect("Install the pinned Blood compiler and fetch blood/policy dependencies.");
    assert!(status.success(), "Blood policy build failed");
    let declarations = fs::read_to_string(header).unwrap();
    for required in [
        "extern uint8_t vapor_delivery_v1(uint8_t launch, uint8_t phase, uint8_t event);",
        "extern uint32_t vapor_answer_v1(uint8_t count, uint8_t caps, uint8_t stage, uint16_t selected, uint8_t action);",
        "extern uint8_t vapor_admit_v1(uint32_t action, uint64_t picked, uint64_t current, uint8_t caps);",
        "extern uint64_t vapor_typeset_v1(const uint8_t *source_ptr, size_t source_len, uint64_t *out_ptr, size_t out_len);",
        "extern uint64_t vapor_reader_v1(uint8_t flags, uint32_t asks, uint32_t missions, const uint8_t *code_ptr, size_t code_len, uint64_t *out_ptr, size_t out_len);",
        "extern uint64_t vapor_edit_v1(const uint8_t *source_ptr, size_t source_len, uint64_t anchor, uint64_t caret, const uint8_t *insert_ptr, size_t insert_len, uint8_t *out_ptr, size_t out_len);",
        "extern uint8_t vapor_style_v1(uint32_t width, uint16_t zoom, uint8_t compact, uint16_t *sizes_ptr, size_t sizes_len);",
        "extern uint8_t vapor_marks_v1(const uint64_t *query_ptr, size_t query_len, const uint32_t *line_ptr, size_t line_len, uint8_t flags, uint64_t *trail_ptr, size_t trail_len, uint8_t *marks_ptr, size_t marks_len);",
        "extern uint64_t vapor_search_v1(const uint64_t *query_ptr, size_t query_len, const uint32_t *lines_ptr, size_t lines_len, uint64_t *hits_ptr, size_t hits_len);",
        "extern uint8_t vapor_correspond_v1(uint8_t flags);",
        "extern uint64_t vapor_read_v1(uint32_t seen, uint32_t top, uint32_t bottom, uint32_t height, uint64_t since, uint64_t now);",
        "extern uint8_t vapor_session_path_v1(uint8_t facts, uint8_t surface);",
        "extern uint8_t vapor_browser_v1(uint8_t phase, uint8_t event, uint64_t waiting, uint64_t number);",
        "extern uint8_t vapor_reply_watch_v1(uint8_t state, uint8_t timing, uint8_t event, uint64_t elapsed);",
        "extern uint8_t vapor_setup_v1(uint16_t facts, uint8_t choices);",
        "extern uint8_t vapor_permission_v1(const uint8_t *items_ptr, size_t items_len);",
        "extern uint8_t vapor_menu_v1(uint8_t *rows_ptr, size_t rows_len);",
        "extern uint8_t vapor_consent_v1(uint8_t facts);",
        "extern uint8_t vapor_rollout_v1(uint8_t facts, uint8_t bucket, uint8_t percent);",
        "extern uint8_t vapor_counts_v1(uint8_t layout, uint64_t *n_ptr, size_t n_len);",
        "extern uint8_t vapor_record_v1(uint8_t state, uint8_t kind, uint8_t facts);",
        "extern uint8_t vapor_recent_v1(uint8_t flags);",
        "extern uint8_t vapor_recovery_v1(uint8_t state, uint8_t slot, uint8_t files, uint8_t flags, uint8_t *out_ptr, size_t out_len);",
        "extern uint8_t vapor_switch_v1(uint8_t flags, uint8_t pick);",
        "extern uint8_t vapor_reference_v1(uint8_t flags);",
        "extern uint16_t vapor_visits_v1(uint16_t back, uint16_t ahead, uint8_t flags);",
        "extern uint8_t vapor_row_v1(uint8_t previous, uint8_t current, uint8_t facts);",
        "extern uint64_t vapor_path_tail_v1(const uint8_t *here_ptr, size_t here_len, const uint8_t *other_ptr, size_t other_len);",
        "extern uint8_t vapor_sections_v1(uint8_t filter, uint8_t *rows_ptr, size_t rows_len, uint32_t *counts_ptr, size_t counts_len);",
        "extern uint64_t vapor_focus_v1(uint8_t by_key, uint64_t here, uint64_t first, uint64_t last, uint64_t count);",
        "extern uint8_t vapor_mission_v1(uint8_t flags, uint64_t now, uint64_t report, uint64_t poll);",
        "extern uint8_t vapor_watch_v1(uint8_t flags, const uint64_t *times_ptr, size_t times_len, uint64_t *until_ptr, size_t until_len);",
        "extern uint8_t vapor_forecast_v1(uint64_t previous, uint64_t latest, uint64_t now, uint8_t resets, uint64_t back);",
        "extern uint8_t vapor_page_v1(uint8_t mode, const uint64_t *bounds_ptr, size_t bounds_len, const uint64_t *rows_ptr, size_t rows_len, uint64_t *cursor_ptr, size_t cursor_len);",
        "extern uint64_t vapor_retained_v1(uint64_t aged, uint64_t head, uint64_t previous, uint64_t capacity);",
        "extern uint8_t vapor_reservations_v1(uint8_t op, uint8_t named, uint8_t *rows_ptr, size_t rows_len);",
        "extern uint8_t vapor_notice_v1(uint8_t op, uint8_t flags, uint64_t now, uint64_t updated, uint64_t until, uint64_t expires, uint64_t arg);",
        "extern uint8_t vapor_join_v1(uint8_t flags, uint64_t start, uint64_t added, uint64_t next, uint64_t removed);",
        "extern uint32_t vapor_paint_v1(uint8_t *cells_ptr, size_t cells_len);",
        "extern uint8_t vapor_turn_v1(uint8_t step, uint8_t flags, uint64_t now, uint64_t due);",
        "extern uint8_t vapor_reach_v1(uint8_t flags, uint16_t column, uint16_t start, uint16_t width);",
        "extern uint32_t vapor_panes_v1(uint8_t flags);",
        "extern uint8_t vapor_toolbar_v1(uint8_t page, uint8_t menu, uint8_t mode);",
        "extern uint32_t vapor_navigation_v1(uint8_t section, uint8_t caps);",
        "extern uint8_t vapor_replacement_v1(uint8_t flags, uint64_t elapsed_ms);",
        "extern uint8_t vapor_held_v1(uint64_t first, uint64_t at);",
        "extern uint8_t vapor_observe_v1(uint8_t flags, uint64_t reserve, uint64_t recover, uint64_t prior, uint64_t current);",
        "extern int32_t vaporpolicy_rt_last_trap_code(void);",
    ] {
        assert!(
            declarations.lines().any(|line| line == required),
            "Unexpected Blood ABI. Check {required}"
        );
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        darwin_waits(&out);
    }
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=vapor_policy");
}

/// Darwin's address waits only ship on 14.4 and later. Resolve Blood's two
/// internal calls during a partial link, keeping these names local to this
/// object so unrelated libraries still get the platform's implementations.
#[cfg(feature = "blood")]
fn darwin_waits(out: &std::path::Path) {
    use std::{env, fs, process::Command};
    println!("cargo:rerun-if-changed=apple_wait.c");
    let run = |name: &str, args: &[&str]| {
        let result = Command::new(name)
            .args(args)
            .current_dir(out)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{name} failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        result.stdout
    };
    let archive = "libvapor_policy.a";
    let members = String::from_utf8(run("ar", &["-t", archive])).unwrap();
    assert_eq!(
        members
            .lines()
            .filter(|name| !name.starts_with("__.SYMDEF"))
            .collect::<Vec<_>>(),
        ["prelink.o"]
    );
    fs::write(
        out.join("policy.o"),
        run("ar", &["-p", archive, "prelink.o"]),
    )
    .unwrap();
    let target = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64-apple-macos14.0",
        "x86_64" => "x86_64-apple-macos14.0",
        other => panic!("Unsupported macOS architecture {other}"),
    };
    let wait = env::current_dir().unwrap().join("apple_wait.c");
    let wait = wait.to_str().expect("compiler input path must be UTF-8");
    run(
        "clang",
        &[
            "-target", target, "-Oz", "-std=c11", "-c", wait, "-o", "wait.o",
        ],
    );
    run(
        "clang",
        &[
            "-target",
            target,
            "-nostdlib",
            "-r",
            "policy.o",
            "wait.o",
            "-o",
            "private.o",
        ],
    );
    let external = String::from_utf8(run("nm", &["-g", "private.o"])).unwrap();
    assert!(
        !external.contains("_os_sync_"),
        "Unexpected public Darwin wait symbol"
    );
    let local = "libvapor_private.a";
    let _ = fs::remove_file(out.join(local));
    run("ar", &["rcs", local, "private.o"]);
    fs::rename(out.join(local), out.join(archive)).unwrap();
}
