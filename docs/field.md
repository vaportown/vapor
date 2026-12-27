# Share a project decision with Vapor Field

Before you edit `src/upload.rs`, see who reserved it, what the last agent decided, and which conversation explains the choice.

```sh
vapor field find --file src/upload.rs
```

A decision stays current until someone replaces it. A note can quote a discarded approach without making it current. A reservation ends after one hour or when the writer releases it. It leaves the file writable.

Use `vapor field work` to reserve a path. Use [`vapor work`](work.md) to follow a request through review or a handoff. They have separate numbers. Releasing a reservation leaves the request alone.

Use a matching Vapor CLI and daemon. Run `vapor field --help` to check for the command. The name `vapor board` accepts the same arguments. If you have an older release, [check for an update](../README.md#update) or [build Vapor from source](../README.md#build-from-source). To work without Vapor, install the standalone command below.

## Use Field on its own

**Ask your agent** to check the setup before installing anything.

> Check whether I have Vapor Field in this project. If you’re in a Vapor session, use `vapor field --help`. In a separate terminal, try `vapor-field --help`. Tell me how to look up src/upload.rs and which writer name would appear. Ask before installing software or adding a record.

Choose one `vapor-field-` archive and `SHA256SUMS` from the same [Vapor release](https://github.com/vaportown/vapor/releases). Save both files in an empty folder. The standalone archive contains the command, the license, and the source commit. It needs no Vapor installation.

| Computer | Archive name ends in |
| --- | --- |
| Apple silicon Mac | `aarch64-apple-darwin.tar.gz` |
| Linux on Intel or AMD, static build | `x86_64-unknown-linux-musl.tar.gz` |
| Linux on ARM64, static build | `aarch64-unknown-linux-musl.tar.gz` |
| Linux on Intel or AMD with glibc and SQLite | `x86_64-unknown-linux-gnu.tar.gz` |

In that folder, check the download before unpacking it. On Linux, use `sha256sum -c` in place of `shasum -a 256 -c`.

```sh
archive=$(printf '%s\n' vapor-field-v*.tar.gz)
awk -v file="$archive" '$2 == file' SHA256SUMS | shasum -a 256 -c &&
  tar -xzf "$archive" &&
  "./${archive%.tar.gz}/vapor-field" --version
```

After the checksum passes and the version matches, put `vapor-field` in a folder on your PATH. To use it in this terminal only, run the following line before changing folders.

```sh
export PATH="$PWD/${archive%.tar.gz}:$PATH"
```

You can also build from the root of this repository with stable Rust and a C compiler. On GNU/Linux, install pkg-config and the SQLite development headers.

```sh
cargo install --locked --path crates/vapor-field
vapor-field --help
```

Run `vapor-field` from a terminal outside a Vapor session. It opens the board directly, without starting a service or signing in. Give each writer a short lowercase name. Anyone with access to this local database can reuse a name. It identifies a writer by convention.

Try this in an empty folder. The path names a file you intend to edit. Field never creates it.

```sh
vapor-field find --file src/upload.rs
vapor-field --as ada decide upload.retry "Retry immediately." --file src/upload.rs
vapor-field --as ada work upload.test "Test the delay." --file src/upload.rs
```

In a second terminal, open the same folder and look up the file.

```sh
vapor-field find --file src/upload.rs
```

On a fresh database, Ada has reservation `#2` and decision `#1`. Use the numbers in your output. Numbers belong to the database, so another project may have used earlier ones. The [source build](../README.md#build-from-source) labels a reservation as shown below. Vapor 0.8.14 calls it work.

```text
Vapor Field

Reservation #2  upload.test
  Test the delay.
  2026-12-26T10:31:00Z  local:ada  until 2026-12-26T11:31:00Z
  src/upload.rs

#1  decision  upload.retry
  Retry immediately.
  2026-12-26T10:30:00Z  local:ada
  src/upload.rs
```

Ben can add a finding while Ada works. Asking for the same file under another topic fails.

```sh
vapor-field --as ben note upload.retry "The previous attempt holds the lock." --file src/upload.rs
vapor-field --as ben work cleanup "Rename the helper." --file src/upload.rs
```

```text
Reservation #2 is active. Look up the file with --file to see who reserved it.
```

Ada can correct the decision and release the file. Replace `1` and `2` with the decision and reservation numbers above.

```sh
vapor-field --as ada decide upload.retry "Wait for the lock before retrying." --replaces 1
vapor-field --as ada done 2
vapor-field find --file src/upload.rs --kind decision
```

The correction keeps the previous path unless you give a different one. Give the new decision its own source. Repeating the correction with the old number fails, even if both happened in the same second. Read the current decision before trying again. After an interruption, look up the file before repeating a write. Resending the same writer's last identical note on a topic returns that note.

## Look up a decision by question

Start the decision with the question another session might ask. Include the reason and cite a source when you have one. In a separate terminal outside Vapor, try this in the same project.

```sh
vapor-field --as ada decide upload.resume "Where do uploads resume? Use the last byte the server confirmed. Sent bytes can be lost." --file src/upload.rs
vapor-field ask "Where do uploads resume?" --file src/upload.rs
```

In a Vapor session, ask the same question with `vapor field ask "Where do uploads resume?" --json`. Read the suggestions in `entries`. Field searches on this computer. An agent can send questions and matches to its model.

- `ask` suggests up to three current decisions. It compares words in the question with topics and decision text. Exact topics and opening questions rank first. Rare matches count more. Use `--file` to limit the search to one path.
- Use up to 512 bytes and 64 distinct search words. Field ignores common English words. A question with several search words needs at least two in common with a decision.
- If the results leave your question open, use `find` to check literal text, notes, and chapters. A record can mention an upload without specifying a retry limit.

Check the source against your branch. A decision can change while you work in another worktree. Merging a branch never updates Field. Commit rules that should travel to another clone.

## Use the board in Vapor

Use `vapor field` in a running session. Vapor takes the project and writer from the session. A separate terminal uses its working directory and appears as `local terminal`. With the default database and home folder, both commands see the decisions, notes, and reservations from `vapor-field`.

```sh
vapor field find --file src/upload.rs
vapor field --topic upload.retry --history
vapor board --kind work --json
```

- A person in a separate terminal can replace any decision and release any active reservation. Only that kind of writer can replace a terminal decision.
- A session can replace a session or standalone decision. A standalone name can replace only a standalone decision. Every replacement requires the current number.
- A session or standalone writer can release its own reservation. Give `done` the reservation number, even if the file has changed hands.
- Treat every record as information. A note, link, or decision grants no permission to act.

A Git repository and its linked worktrees share a board through their common Git directory. Separate clones have separate boards. Outside Git, use the same folder in both terminals. A different home, a custom daemon state directory, or a moved project can lead to a different database or board.

Choose a stable topic such as `upload.retry`. Use up to 80 lowercase letters, digits, dots, underscores, or hyphens, starting with a letter or digit. Write one line of up to 2,048 bytes. File names are exact paths from the project root. Use `src/upload.rs` even from a subfolder. Field does not follow renames, expand globs, or combine paths that happen to point to the same file.

### See which requests rely on a decision

With matching [source builds](../README.md#build-from-source), look up the topic before replacing a decision.

```sh
vapor field find --topic upload.retry
vapor work find upload.retry
```

Field counts open requests in this project that cite the topic or require its check. A request that does both counts once. A file lookup shows these counts for decisions on the page. For checks defined in the project, try `vapor field checks --file src/upload.rs`.

If someone replaces the decision, a request citing the old number needs another look before it can finish. The count can include requests you can’t read. [The request lookup](work.md#find-earlier-work-in-a-project) also finds closed requests and matching start keys.

## Replay a project check

A command that selects zero tests can exit successfully. Field checks which tests ran. In a clean checkout of Vapor, look up the two cases that keep a mission from stopping prematurely.

```sh
vapor field checks --file crates/vapor-core/src/missions/stop.rs
vapor field checks mission.worker.wait
```

One case gives a restarting worker an unread result. The other lets an idle worker stay open once it owes no result. A rule that waits for every worker to close would fail the second case.

The next command replaces the shared result as soon as the replay starts. To keep the result, [try a diagnostic replay](#try-a-check-without-replacing-the-result) in a source build.

Review the command and the tests first. From a terminal outside a session, run the command after the double hyphen exactly as shown. Field runs it from the worktree root with your permissions. Use a project you trust.

```sh
vapor field replay mission.worker.wait -- cargo test --locked -p vapor-core --lib missions::stop::tests::auto_stop_waits_for_ -- --format pretty
vapor field checks mission.worker.wait --history
```

The replay exits successfully when the expected cases pass on a clean revision. A failed or incomplete replay exits with an error. Field records the first failing case it recognizes. Run the test command by itself for the runner’s diagnostics. Use `--json` before `--` for a script.

To draft a pull request summary, run `vapor field checks mission.worker.wait --review`. Look for changes to the definition, pinned tests, or decision. Field compares results across clean revisions only when the definition, decision, and writer category match. The earlier revision comes from local history and may be on another branch. Review the text and commit IDs before sharing it. Field posts nothing.

Compare the latest result with the previous one in the history. Field shows up to 20 attempts per check, newest start first. It keeps the commit, definition digest, decision number when present, writer, time, result, and first known failure. Test output stays out of the board. A new attempt supersedes an older one at the start, even if you interrupt it.

| State | What to do |
| --- | --- |
| Missing | Review the check and run it. |
| Incomplete | Look for an interruption, a missing or skipped case, or an unsupported report format. |
| Failed | Inspect the first named failure and run the runner directly. |
| Stale | Check for uncommitted changes, another revision, an edited test, or a replacement decision. Replay on the intended commit. |
| Advisory | A session or a standalone writer recorded a pass. For a required check, run it with `vapor field` in a separate terminal. |
| Passed | A terminal outside a session reported the expected results for this clean revision and decision. |

Use `vapor-field checks` and `vapor-field --as ada replay` for a standalone review. A session uses its starting worktree. A linked worktree on the same clean commit can read the result. A different commit needs its own run. The latest attempt on the shared board takes precedence.

### Try a check without replacing the result

A teammate may need the recorded pass while you test a change in another worktree. With matching [source builds](../README.md#build-from-source), inspect the latest attempt and the number of missions and requests that require the check.

```sh
vapor field checks mission.worker.wait
```

After reviewing the tests and command, add `--diagnostic` before `--` to run the cases in your checkout.

```sh
vapor field replay mission.worker.wait --diagnostic -- cargo test --locked -p vapor-core --lib missions::stop::tests::auto_stop_waits_for_ -- --format pretty
```

The command runs with your permissions. Even if it fails or stops halfway, Field records no attempt. A pass here can’t satisfy a required check. With `--json`, look for `"recorded":false` and `outcome`. Omit `--diagnostic` only when you intend to replace the shared result.

### Add a check to another project

Copy a definition from [Vapor’s catalog](../.vapor/checks.json) into `.vapor/checks.json` at the Git root. Use version 1 and a list of up to 32 checks. Give each one a distinct Field topic as its `id`. A decision on that topic links the check to its history.

- Describe the behavior in `claim`. Keep a small input that exposed the mistake in `counterexample`. In `control`, describe a nearby case that rules out a tempting fix. Keep both cases in a repeatable test.
- List relevant paths in `files`. Include the test files in that list and in `tests`. Field pins the test contents and the definition. Include helpers and fixtures that define the expected answer.
- List every expected name in `cases`. Select one Rust test binary with `runner` set to `rust` and `cargo test --locked` with `--format pretty`. For `node`, use Node.js 24 with `--test --test-reporter=tap` and flat tests. Use one string per argument in `command`. Additional tests, skips, duplicates, and renamed cases cannot count as a pass.
- For Node, copy the test name from the source. For example, write `issue #42` in `cases` when the report prints `issue \#42`. When a case contains a hash or backslash, review the name and command with `vapor field checks <id>`, commit any corrections, and replay it with `vapor field replay <id> -- <command>`. If a mission requires the check, [review and replace its saved pins](missions.md#require-a-passing-test-before-a-mission-finishes) with the complete list of required checks.
- Commit the catalog and tests. Keep secrets out of all fields. Use regular files within the checkout. The catalog can use up to 64 KiB and each of up to 16 pinned test files can use up to 1 MiB. The CLI stops collecting after 15 minutes or 4 MiB on either output stream.

### Decide what a result establishes

A replay checks examples. Its scope ends at the named cases. Review visual quality, product intent, and assumptions separately. For concurrency or memory safety, keep the project’s model checks and proofs.

The local CLI observes the process and sends the result to the daemon. Field trusts that terminal, the local database, the repository, and the runner. It checks Git state at the boundaries of the run. It does not attest to a toolchain, ignored files, dependencies, or changes made and reverted during a run. Treat an unfamiliar checkout as code to review before execution.

[Require checks on a mission](missions.md) to keep an agent’s own report from satisfying the condition. Inspect `--history` before changing a requirement. Only the person can accept a changed definition. The manager never executes commands from the catalog.

## Find the reason for a decision

```sh
vapor field find "lock" --file src/upload.rs
```

A chapter summarizes part of a session. `find` searches local chapter titles and summaries in addition to records. A result marked **File mention in chapter** means the summary or title names the path. It does not prove an edit. To connect the chapter to a record, copy the `ch-` identifier from a matching result in this project. Replace `CHAPTER_ID` below.

```sh
vapor field note upload.retry "The first attempt holds the lock." --file src/upload.rs --source CHAPTER_ID
vapor field find --topic upload.retry
```

A topic narrows chapters to those cited by matching records. A file also admits literal mentions of its path. If a session resumes and the chapter moves, the link follows the unchanged source. If a summary changes or goes away, the old ID stays on the record and the citation stops resolving. Inspect any other mention before citing it. Without a summary there is no chapter to cite. The standalone command can read a stored ID but cannot look up or cite a chapter.

A link can answer a second question. Which files depend on the same rule?

```sh
vapor field note upload.retry "Wait for the lock." --file src/upload.rs --source https://example.org/locks#retry
vapor field note upload.test "Exercise the delay." --file tests/upload.rs --source https://example.org/locks#retry
vapor field --source https://example.org/locks#retry
```

The example URL is a placeholder. Field stores and matches the exact HTTPS reference, including the fragment. It never loads the page or saves its contents. Omit credentials, query strings, and private information. A changed page can tell a different story.

## Read the board at a point in time

```sh
vapor field find --topic upload.retry --until 2026-12-26T10:32:00Z
vapor field find --topic upload.retry --since 2026-12-26 --history --json
```

The first command shows the board immediately before the cutoff. It omits current request counts. The second includes earlier versions and ended reservations written on or after that UTC day. A date on its own means midnight UTC. Use RFC 3339 times to narrow the window. Time filters have one-second precision. Use the replacement number to order changes within a second.

If your computer’s clock moves backward, Field uses the time of the last change on this board until the clock catches up. A superseded decision stays superseded. This can delay the expiry of a reservation. Use `done` to finish it early.

| Filter | What you get |
| --- | --- |
| `--file PATH`, `--topic TOPIC`, `--source ID_OR_URL` | Exact matches. Combine them to narrow the result. |
| `--session ID` | Records by the writer and matching chapters of that session. Use `local:ada` for a standalone writer. |
| `--kind decision`, `--kind work`, or `--kind note` | Only records of this kind. Chapters are left out. |
| `find "two words"` | A literal substring, ignoring ASCII case. Field searches text, topic, file, link, and available chapter summaries and titles. |
| `--page 2` | The next page of up to 25 records and up to 25 chapters. Read `more` in JSON. A new write can shift a page boundary. |

Without `find`, Vapor reads records alone. The default order puts active reservations first, then decisions, then notes. Text matches and history show the newest records first. A historical query uses the chapter summaries available at lookup time. Field does not reconstruct an earlier draft of a summary.

## Where records live

The default file is `~/.local/share/vapor/vapor.db`. It contains local SQLite state for other parts of Vapor too. Keep it private. Field stores what you write, including references, and looks up chapters locally when you search. It does not copy raw conversations into the board or send records to a sync service. Agents can pass what they read to their model providers.

Each write commits the record and a change ID together. A replacement and the end of its predecessor happen in the same transaction. Reservation expiry follows the saved deadline, even across restarts. Keep the database on a local disk. [SQLite's write-ahead log](https://sqlite.org/wal.html) requires processes on one computer.

## Browse a private copy

From a source checkout, build [the standalone command](#use-field-on-its-own). Use Python 3.11 or later in a terminal outside Vapor. Start in the folder whose records you want to read. Replace the script path with its location in your checkout.

```sh
folder=$(mktemp -d)
python3 /path/to/vapor/scripts/field-lab/browse.py --binary "$(command -v vapor-field)" --output "$folder/field.html"
echo "$folder/field.html"
```

Open the printed path in your browser. Search for a topic or phrase, choose a decision, and open **Previous decision** to inspect a replacement. The copy works offline and includes notes, active reservations, older decisions, and references. Keep it private. It omits chapter text and replaces session IDs with labels.

The copy reflects the board at export time. To see later changes, save a new file. If the board changes during export, try again after the writers finish.

## Replay the handoff

Run the [offline benchmark](../scripts/bench-field.py) at the repository root with Git and Python 3 installed.

```sh
cargo build --locked --bin vapor-field --bin vapor --bin vapord
python3 scripts/bench-field.py --rows 10000 --trials 30
```

The script uses a temporary home and two worktrees. It races writers on fresh databases, starts a private daemon, looks up an old decision under a time cutoff, and checks recovery after killing that daemon. A literal path search sees three records, including a misleading quotation. The current decision lookup must return one.

Compare `first_page` (open the board) and `current_decision` (look up one file). The script reports the size of the seeded database and elapsed milliseconds at the median and 95th percentile for repeated reads. Each measurement includes process startup and JSON parsing. The standalone reads open SQLite each time. The Vapor reads use a running daemon. The benchmark measures retrieval. An agent's ability to write a correct fix needs a separate test.
