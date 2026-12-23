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

## What happens without you

The manager is a small program in `vapord`. When a worker finishes, something goes wrong, you answer, or the next check is due, it wakes a model on one of your logins. The model reads the log, each worker's last answer, and the changes on its branch. On Claude Code it can also open files in the folders of the mission and its workers. It can't run a command, change a file, or open a web page, even when a file or a worker asks for that. One turn takes at most ten minutes, and a mission gets at most six an hour.

- A worker that crashes opens again with its conversation. If it crashes a second time before it finishes, the manager decides what to do.
- In a Git repository, each worker gets a branch of its own and a worktree in `~/.local/state/vapor/worktrees`. Vapor removes the worktree after the work is merged. In any other folder, one worker works at a time.
- When no login has room, nothing starts. The mission shows when the first one resets and goes on then.
- After three failed turns in a row, you get an item in **Needs you**. The workers carry on, and the manager tries again after an hour.
- After a restart of Vapor, Rex, or the computer, the mission goes on from its log. Sessions that went away with Rex open again.

If you close the chat, Vapor archives the mission a minute later. If you close the whole Missions group in Rex, its missions pause, and **Needs you** asks whether to resume them.

An archived mission closes its tabs. After a restart of Rex, the tab of a finished worker closes too. A tab stays open if you've used the shell in it.

## Report from a worker

Inside the mission, leave its ID out. Record the result and use a separate question for any decision you need.

```sh
vapor mission log --result "The first example passes on Linux."
vapor ask --no-wait "Should the tutorial also cover macOS?"
```

The answer goes into the mission log. Keep private material out of shared reports. Run `vapor mission --help` for the worker and schedule options.
