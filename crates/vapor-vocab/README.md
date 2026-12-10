# Vapor vocabulary

This unpublished Rust crate describes the arguments of mission effects, the request
and result records in the kernel catalogue, and the event log envelope. The six
client effect builders under `cmd` return a command name and typed arguments.
The same argument vocabulary serves mission programs. The kernel applies issuer
restrictions, grants, and value limits when admitting and starting work.

Run `cargo run -p vapor-vocab --bin gen` from the workspace to regenerate
`src/generated.rs`. The generator reads the kernel vocabulary and event registry
fixtures. Run `bash scripts/check-vocab.sh` to check their examples and compare
the generated file byte for byte.

For JavaScript Mission programs, use the two unpublished declarations in
`programs/` together with TypeScript’s `noLib` option. The language-specific
file describes the worker globals available to authors. The other file types
the `step(state, entry, context)` arguments, mailbox bodies, and effects.
Current mailbox types follow frames from the kernel step. The generated catalogue
also names later wire shapes, including the richer Decision record. See
`programs/authoring.test.ts` for a typed step. These files describe programs for
the library’s current language ID. They are developed here before release.

Run `python3 crates/vapor-vocab/programs/generate.py` from the workspace after
changing the kernel and event fixtures or the reviewed engine allowlist. Add
`--check` to compare both files byte for byte. Run TypeScript 5.9.3 with
`tsc -p crates/vapor-vocab/programs/tsconfig.json` to check an author’s view
of the worker, including the globals and effects an author cannot use.
