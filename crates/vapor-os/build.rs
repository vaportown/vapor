// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

fn main() {
    println!("cargo:rerun-if-changed=src/process/macos_writers.c");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    cc::Build::new()
        .file("src/process/macos_writers.c")
        .compile("vapor_macos_writers");
    println!("cargo:rerun-if-changed=src/rex_presence.m");
    cc::Build::new()
        .file("src/rex_presence.m")
        .flag("-fobjc-arc")
        .compile("vapor_rex_presence");
    println!("cargo:rustc-link-lib=framework=AppKit");
    println!("cargo:rustc-link-lib=framework=Carbon");
    println!("cargo:rustc-link-lib=objc");
    #[cfg(feature = "secrets")]
    {
        println!("cargo:rerun-if-changed=src/secrets/openrouter.m");
        cc::Build::new()
            .file("src/secrets/openrouter.m")
            .flag("-fobjc-arc")
            .compile("vapor_openrouter");
        for framework in ["Foundation", "Security", "LocalAuthentication"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
        println!("cargo:rustc-link-lib=objc");
    }
}
