// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

fn main() {
    println!("cargo:rerun-if-changed=src/host_health/macos.m");
    #[cfg(feature = "host-health")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("src/host_health/macos.m")
            .flag("-fobjc-arc")
            .compile("vapor_host_health");
        for framework in ["Foundation", "IOKit", "SystemConfiguration", "CoreGraphics"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
        println!("cargo:rustc-link-lib=objc");
    }
}
