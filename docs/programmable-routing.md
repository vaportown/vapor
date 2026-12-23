# Read an older routing file

Choose the client and model beside the prompt in Rex. For a terminal session, run the client directly, for example `vapor codex`. Rex owns the layout.

An older installation may have a `routing.toml` file. The examples below describe two formats the compatibility parser recognizes. You can identify a saved default by its top-level key.

```toml
default_provider = "claude"
```

A project rule groups the project and provider in one table.

```toml
[[rules]]
project = "demo"
set_provider = "codex"
```

When moving a project, check the client, model, effort, and folder on the prompt before you start a session.
