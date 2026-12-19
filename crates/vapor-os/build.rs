// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

fn main() {
    println!("cargo:rerun-if-changed=src/process/macos_writers.c");
    println!("cargo:rerun-if-changed=src/host_health/macos.m");
    println!("cargo:rerun-if-changed=src/presence/macos.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    cc::Build::new()
        .file("src/process/macos_writers.c")
        .compile("vapor_macos_writers");
    #[cfg(feature = "secrets")]
    {
        println!("cargo:rerun-if-changed=src/secrets/openrouter.m");
        cc::Build::new()
            .file("src/secrets/openrouter.m")
            .flag("-fobjc-arc")
            .compile("vapor_openrouter");
        for framework in ["Foundation", "Security"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
        println!("cargo:rustc-link-lib=objc");
    }
    #[cfg(feature = "host-health")]
    {
        cc::Build::new()
            .file("src/host_health/macos.m")
            .flag("-fobjc-arc")
            .compile("vapor_host_health");
        for framework in ["Foundation", "IOKit", "SystemConfiguration", "CoreGraphics"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
        println!("cargo:rustc-link-lib=objc");
    }
    #[cfg(feature = "presence")]
    {
        cc::Build::new()
            .file("src/presence/macos.m")
            .flag("-fobjc-arc")
            .compile("vapor_presence");
        for framework in [
            "Foundation",
            "IOKit",
            "CoreGraphics",
            "CoreAudio",
            "CoreMediaIO",
        ] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
