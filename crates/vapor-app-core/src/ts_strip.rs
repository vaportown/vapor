// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Compile plain TypeScript plug-ins to JavaScript once per registration.
use oxc_allocator::Allocator;
use oxc_codegen::Codegen;
use oxc_parser::Parser;
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;
use oxc_transformer::{TransformOptions, Transformer};
use std::path::Path;

pub fn strip_typescript(src: &str) -> Result<String, String> {
    if src.len() > 256 * 1024 {
        return Err("plugin exceeds 256 KiB source limit".into());
    }
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, src, SourceType::ts()).parse();
    if let Some(err) = parsed.diagnostics.first() {
        return Err(err.to_string());
    }
    let mut program = parsed.program;
    // Oxc needs the member values to distinguish string aliases from numeric
    // enum members, which also have a reverse mapping.
    let checked = SemanticBuilder::new().with_enum_eval(true).build(&program);
    if let Some(err) = checked.diagnostics.first() {
        return Err(err.to_string());
    }
    let transformed = Transformer::new(
        &allocator,
        Path::new("plugin.ts"),
        &TransformOptions::default(),
    )
    .build_with_scoping(checked.semantic.into_scoping(), &mut program);
    if let Some(err) = transformed.diagnostics.first() {
        return Err(err.to_string());
    }
    Ok(Codegen::new().build(&program).code)
}
