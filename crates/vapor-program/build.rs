//! Passes this crate's Rust optimisation level to the build id. Cargo gives a build
//! script its package's level in `OPT_LEVEL`; there is no `cfg` for it. Nothing else.

fn main() {
    let level = std::env::var("OPT_LEVEL").unwrap_or_else(|_| "unknown".to_owned());
    println!("cargo:rustc-env=VAPOR_PROGRAM_OPT_LEVEL={level}");
    println!("cargo:rerun-if-changed=build.rs");
}
