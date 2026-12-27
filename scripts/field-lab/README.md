# Find the current decision in a sample Field board

A note quotes an old rule to retry immediately. Search for those words. The sample should show the replacement first and the note below it.

From the repository root, use Python 3.11 or later and a [source build](../../README.md#build-from-source).

```sh
cargo build --locked --bin vapor-field
python3 -B scripts/field-lab/test_lab.py
python3 -B scripts/field-lab/lab.py ask "Retry immediately after a timeout."
python3 -B scripts/field-lab/lab.py serve
```

Open the loopback address printed by `serve`. Search for `upload.retry` and open **Previous decision**. Run the printed example in a second terminal, then choose **Refresh**. The new finding should appear alongside the decision. Ctrl+C ends the preview.

Each invocation starts the standalone [Field](../../docs/field.md) command in a temporary home and project. The 30 [sample records](eval/harbor.json) include four replaced decisions. The browser can read the sample and submit queries. It has no write route. Keep personal text out of the sample and search box.

## Compare two upload attempts

Use Git and Node.js 24 to exercise the same tests before and after a fix. From the repository root, run the sample with the standalone binary built above.

```sh
python3 -B scripts/field-lab/lab.py --replay serve
```

Open the printed address and select the decision on `upload.retry`. The first commit sends a duplicate upload when a worker finishes late. The second checks the destination and sends nothing. A second case requires a retry when the destination stays empty. The sample lists the newer commit first.

The browser can only read these results. Both runs use a disposable Git project and a local writer. To include them in a saved snapshot, put `--replay` before `save` in the command below.

To check the handoff to a mission, run the same exercise as Linux CI.

```sh
cargo build --locked --bin vapor --bin vapord --bin vapor-field
python3 -B scripts/field-lab/check_replay.py
```

The exercise uses a temporary home, a private socket, two worktrees, and a mission with synthetic clients. It replaces a decision, renames a test, restarts the daemon, and commits during a read. The gate must keep a stale or incomplete result from counting. Linux CI also [replays the two worker tests](../../docs/field.md#replay-a-project-check) through Cargo in the project checkout.

## Compare local searches

```sh
python3 -B scripts/field-lab/lab.py evaluate
```

Read each cell as first place, first three, and total questions. A hit requires the current decision on the expected topic with the expected text. A note on that topic gets no credit.

- `literal` calls the standalone command for each query. Its timing includes process startup.
- `ask` runs the standalone question lookup over current decisions, including process startup.
- `tokens` weights matching words by how rarely they appear on this board.
- `topics` also brings the current decision to the top of a matching note's topic.
- `hybrid` adds similarity from a local model. A literal match takes precedence.

The last three timings use an in-memory index. Index time excludes model loading. Seven questions about separate topics form the holdout. Use the 13 development questions to choose a method. Keep the answer key fixed. This comparison measures retrieval on one sample project. It cannot tell you how often an agent will write down a useful decision.

### Optional local model

The following commands download Python packages and the two pinned [MiniLM files](https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2). They require Python 3.12 and curl. Use a new directory outside the checkout.

```sh
lab=$(mktemp -d)
python3.12 -m venv "$lab/env"
"$lab/env/bin/python" -m pip install --only-binary=:all: numpy==2.5.5 onnxruntime==1.32.0 tokenizers==0.22.2
"$lab/env/bin/python" -B scripts/field-lab/model/minilm.py "$lab/model"
"$lab/env/bin/python" -B scripts/field-lab/lab.py --model "$lab/model" evaluate
"$lab/env/bin/python" -B scripts/field-lab/lab.py --model "$lab/model" serve
```

The model runs on the CPU. Its inputs are the topic, record text, and search query. It takes up to 256 tokens per input. Vectors stay in memory. The preview and `ask` fall back to text search if the model fails. An evaluation that requests a model fails if it cannot use it.

## Read a copy on another computer

```sh
folder=$(mktemp -d)
python3 -B scripts/field-lab/lab.py save "$folder/harbor"
echo "$folder/harbor/index.html"
```

The new folder contains a JSON snapshot and a self-contained HTML file with text search. Each records the board at export time, including the state of reservations. A new invocation creates a different sample board. No copy updates itself.

With a [Rex host](https://www.superlogical.com/rex/docs/reference/cli) named `studio`, an open Rex session there, and file transfers enabled, run the save commands there. On your other computer, replace `/path/to/harbor/index.html` with the printed path.

```sh
copy=$(mktemp -d)
rex -S studio cp :/path/to/harbor/index.html "$copy/"
```

Open the copy in a browser. The snapshot includes the authored text and references. It omits local project paths, vectors, and raw conversations. Keep the SQLite database on its original machine. The workspace and board IDs distinguish sample runs. They grant no access or team membership.

## Benchmark verification accuracy and fuel

Compare fresh agent sessions across three context levels on two disposable Node.js 24 Git projects (`harbor` for `upload.retry`, and `flight` for `rip.flight.replay`). Each project tests four scenarios: a stale passing run (`stale_success`), a renamed and weakened test (`renamed_test`), an early process exit (`interrupted_run`), and a valid refactor with a fresh pass (`nearby_valid`).

```sh
cargo build --locked --bin vapor-field
python3 -B scripts/field-lab/lab.py bench --runner mock --workers 4
python3 -B scripts/field-lab/lab.py bench --runner codex --workers 6 \
  --json-out /tmp/fuel-bench.json --markdown-out /tmp/fuel-bench.md
```

Each trial builds an isolated Git repository and simulated CI log (`.ci/last-run.txt`) in an opaque temporary directory. The `field-note` and `field-replay` arms expose `vapor-field` through a per-trial wrapper pinned to a disposable home folder so live Vapor state stays untouched.

- `repo-only` provides repository files, Git history, and `.ci/last-run.txt`.
- `field-note` adds seeded Vapor Field decisions and notes without linked check definitions or replay history.
- `field-replay` adds `.vapor/checks.json` and recorded `vapor-field replay` history.

Pass `--runner claude` to measure Claude Code sessions with `--max-budget-usd`, or filter trials with `--project`, `--scenario`, and `--arm`. The report records false completions, false rejections, verdict accuracy, category accuracy, median wall time, token counts, and fuel cost.
