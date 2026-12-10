# Kernel fixtures

`vocabulary-1.json` is generated from the catalogue in `src/vocabulary.rs`; never edit it by hand. To regenerate it, run `cargo test -p vapor-kernel the_vocabulary_fixture_is_generated_from_the_code`: when the file and the code differ, the test writes the generated file under the system's temporary folder, prints its path, and fails. Copy that file over this one if the change is meant.
