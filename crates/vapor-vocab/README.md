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
