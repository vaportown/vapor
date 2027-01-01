// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Vapor carries its macOS helper programs inside itself: `vapor-voice` (dictation) and
//! `vapor-guide` (non-blocking setup walkthroughs). `scripts/build-voice.sh` and
//! `scripts/build-guide.sh` compile them on a Mac, and `VAPOR_VOICE` / `VAPOR_GUIDE` name the
//! files during the build. Without them a build is still complete, and the helpers stay empty.

fn embed(env_name: &str, out_name: &str, cfg_name: &str) {
    println!("cargo:rerun-if-env-changed={env_name}");
    println!("cargo:rustc-check-cfg=cfg({cfg_name})");
    let folder = std::env::var_os("OUT_DIR").expect("cargo names the folder");
    let inside = std::path::Path::new(&folder).join(out_name);
    let program = match std::env::var_os(env_name) {
        Some(path) => {
            let path = std::path::PathBuf::from(path);
            println!("cargo:rerun-if-changed={}", path.display());
            println!("cargo:rustc-cfg={cfg_name}");
            let program = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("{env_name} names a readable file: {e}"));
            assert!(!program.is_empty(), "{env_name} names an empty file");
            // The archive check finds each program by name and length,
            // then compares all the decompressed bytes to the signed file.
            let mut packed = out_name.as_bytes().to_vec();
            packed.push(0);
            let size = u32::try_from(program.len()).expect("macOS helper fits a u32");
            packed.extend_from_slice(&size.to_le_bytes());
            packed.extend(miniz_oxide::deflate::compress_to_vec_zlib(&program, 9));
            packed
        }
        None => Vec::new(),
    };
    std::fs::write(inside, program).expect("the build folder takes the file");
}

/// The terminal supplies the color. Keep one byte of coverage per pixel.
fn marks() {
    println!("cargo:rerun-if-changed=src/marks");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let mut alpha = Vec::new();
    for name in [
        "vapor",
        "claude",
        "codex",
        "antigravity",
        "opencode",
        "grok",
    ] {
        let file = std::fs::File::open(format!("src/marks/{name}.png")).unwrap();
        let mut reader = png::Decoder::new(file).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((info.width, info.height), (40, 40), "{name} must be 40×40");
        assert_eq!(info.color_type, png::ColorType::Rgba);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        let (rgba, _) = pixels[..info.buffer_size()].as_chunks::<4>();
        alpha.extend(rgba.iter().map(|pixel| pixel[3]));
    }
    let packed = miniz_oxide::deflate::compress_to_vec_zlib(&alpha, 9);
    std::fs::write(out.join("marks.z"), packed).unwrap();
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    marks();
    embed("VAPOR_VOICE", "vapor-voice", "voice_inside");
    embed("VAPOR_GUIDE", "vapor-guide", "guide_inside");
}
