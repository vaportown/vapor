// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use std::{env, fs, path::PathBuf};

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for name in ["agy_login.py", "rex_link.lua", "rex_focus.lua"] {
        let path = format!("src/{name}");
        println!("cargo:rerun-if-changed={path}");
        let bytes = fs::read(path).unwrap();
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(&bytes, 9);
        fs::write(out.join(format!("{name}.z")), packed).unwrap();
    }
}
