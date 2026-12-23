# Follow a mission

Choose **Mission** beside the prompt in the Rex screen. Describe what should keep happening, the folder to work in, and what counts as done. For example, ask the manager to keep a tutorial's first example runnable and report any change that needs a decision.

```sh
vapor mission list
vapor mission show "Tutorial" --log 5
```

Replace `Tutorial` with the title or ID from the list. Add `--json` to either command to inspect the result from a script. Use `vapor mission list --all` to include archived missions.

## Change the brief or stop work

Open the mission's chat to change the brief or direct its workers. The manager checks the log and starts workers as needed. A worker can report a result or a problem. It cannot rewrite the brief.

```sh
vapor mission pause "Tutorial"
vapor mission show "Tutorial"
vapor mission resume "Tutorial"
```

Pausing stops new starts. Check the log for work already in progress. Archive a mission with `vapor mission archive "Tutorial"` and bring it back with `vapor mission reopen "Tutorial"`.

## Report from a worker

Inside the mission, leave its ID out. Record the result and use a separate question for any decision you need.

```sh
vapor mission log --result "The first example passes on Linux."
vapor ask --no-wait "Should the tutorial also cover macOS?"
```

The answer goes into the mission log. Keep private material out of shared reports. Run `vapor mission --help` for the worker and schedule options.
