# Event fixtures

`registry-1.json` is generated from the registry in `src/registry.rs`; never edit it by hand. To regenerate it, run `cargo test -p vapor-events the_registry_fixture_is_generated_from_the_code`: when the file and the code differ, the test writes the generated file under the system's temporary folder, prints its path, and fails. Copy that file over this one if the change is meant.
