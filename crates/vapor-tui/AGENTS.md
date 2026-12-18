# Terminal UI (`vapor-tui`) guidelines

`vapor-tui` implements Vapor's interactive Ratatui terminal interface, `tiny-skia` Kitty Graphics overlays, terminal composer, voice dictation state machine, and headless journey tests. It shares state reducers, keybinding intents, and surface tokens with `vapor-app-core` and `vapor-proto` so terminal and native Apple views stay aligned.

## Module map

| Module | Responsibility | Primary types and entrypoints |
| :--- | :--- | :--- |
| `src/lib.rs` | Terminal lifecycle, DEC 2026 synchronized frame loop, signal handling, and event dispatch | `TuiConfig`, `TerminalGuard`, `ExitSignals`, `run_tui`, `run_tui_with_updates` |
| `src/app.rs` | Core state model, tab and pane navigation, key intent dispatch, and daemon action emission | `TuiState`, `ActivePane`, `TuiAction`, `VisibleSessions`, `SummaryRead` |
| `src/app/reply.rs` and `src/app/mission_chat.rs` | Existing session input, delivery receipts and scoped Mission questions | `InputRequest`, `Question`, `Delivery` |
| `src/app/kept.rs` | Keep a live session and address new work to a kept Mission on this host | `Request`, `Response`, `Review` |
| `src/app/original.rs` and `src/app/panel.rs` | Private turn disclosure, attachment previews and conversation tabs | `Original`, `Shared`, `Request` |
| `src/ui.rs` | Root 3-band layout, header, pool split view, footer shortcuts, OSC 8 page links, and Kitty gauge placement | `draw_frame`, `workspace_areas`, `render_kitty_overlay`, `shortcut_rows`, `page_hyperlink` |
| `src/workspace.rs` | Sessions, Forum, Missions, and Plugins tab renderers, context menu items, and composer draft transforms | `draw`, `DRAFT_ACTIONS`, `draft_action_label`, `menu_items`, `ForumIndexScroll`, `visible_icons` |
| `src/pointer.rs` | Frame-scoped mouse hit testing and hover/click/scroll dispatch | `WidgetId`, `FrameCtx`, `TuiState::handle_mouse` |
| `src/scroll.rs` | Visible rows, page distances, scrollbar geometry and wheel events | `Pane`, `position`, `track` |
| `src/app/guide.rs` | Scrollable workspace shortcuts, input ownership and the header trigger | `Guide`, `guide_key` |
| `src/app/navigation.rs` | Route scroll gestures and page boundaries to the active workspace | `scroll_workspace`, `session_page`, `seek` |
| `src/graphics.rs` | `tiny-skia` 2D vector gauges and sparklines, Kitty Graphics PNG chunking, DEC 2026 sync, and OSC 8 links | `GraphicsMode`, `detect_graphics_mode`, `render_capacity_gauge_pixmap`, `encode_kitty_png`, `encode_osc8_link` |
| `src/canvas.rs` | Bounded raster cache and half-block fallback for `ViewNode::Canvas2D` plugin surfaces | `CanvasCache`, `find`, `draw` |
| `src/compose.rs` | Byte-offset Markdown draft editor with undo history and cursor wrapping | `ComposerEdit`, `EditorView`, `LineTone` |
| `src/external_editor.rs` | Temporary-file handoff to `$VISUAL` / `$EDITOR` from the composer (`Ctrl-G`) | `edit` |
| `src/voice.rs` | Pure composer voice state machine (`/voice [hold|tap|off]`, `F2`, Space hold detection) | `Voice`, `VoiceStep`, `VoiceOut`, `parse_command` |
| `src/dictation.rs` | Process driver and reaper for the macOS speech recognition helper | `VoiceDriver`, `Dictation`, `SpeechEvent`, `RecorderReaper` |
| `src/document.rs` | Styled Markdown layout for terminal cells and Mission brief pagination | `Document`, `MissionRows`, `MissionReading`, `MissionPage` |
| `src/wrapped.rs` | Width-aware wrapped document coordinates independent of 16-bit terminal geometry | `Wrapped` |
| `src/session_detail.rs` | Session transcript reader keeping the latest turn in view with scroll clamping | `Sections`, `Reader`, `draw` |
| `src/sessions_view.rs` | Standalone read-only Sessions reader mode | `SessionsPanel`, `SessionsNavigation`, `run` |
| `src/directory.rs` and `src/directory/viewer.rs` | Read one explicitly selected folder for a single visit | `Viewer`, `Request`, `Response` |
| `src/forum_panel.rs` | Read-only Forum profile of `ViewNode` and text sanitization | `clean` |
| `src/forum_thread.rs` | Width-indexed Forum thread view so idle repaints visit only visible rows | `ThreadView`, `Role` |
| `src/app/panel/thread.rs` | Session and search readers that load a thread in either direction | `ThreadPages`, `Step` |
| `src/workflow_view.rs` | Offline linked workflow explorer overlay (`W` from Forum or Mission detail) | `WorkflowPanel`, `LinkedWorkflows`, `run` |
| `src/surface_feed.rs` | Incremental transport frame reducer for the input loop | `SurfaceProjection`, `SurfaceUpdate` |
| `src/keep_awake.rs` | Process-local idle inhibition status and `F12` toggle controller | `Controller`, `Status` |

## Layout invariants

1. **Three-band root layout (`ui::workspace_areas`).** Every frame splits the terminal into a 3-row header, a body of at least 6 rows (`Constraint::Min(6)`), and a dynamic footer (`1 + tab_rows + keep_awake_row`).
2. **Narrow-terminal legibility.** At widths between 27 columns and `tab_width()` (with height at least 13), `tab_rows` wraps the tab bar into two labeled rows so the primary action and recovery shortcuts stay visible. Never hide `Esc` or `q Quit` on narrow windows.
3. **Single source of truth for palette tokens.** Colors come from `vapor_proto::surface` via `ui::color(token)`. Edit `specs/ui/theme.toml` or `specs/ui/workspace.spec.yaml` and run `python3 scripts/generate-surface.py` rather than hardcoding RGB values in widgets.
4. **Register pointer targets where labels draw.** `draw_frame` calls `state.frame.borrow_mut().clear()` at the start of every paint. Every clickable widget must call `state.record(rect, WidgetId::...)` using the rendered `Rect` so `pointer.rs` hit tests match on-screen cells after resize.
5. **OSC 8 hyperlink cleanup.** `render_synchronized_frame` tracks the previous hyperlink cell range (`previous_link`) and repaints those cells when the link moves or disappears, because terminal emulators retain OSC 8 cell attributes across Ratatui diffs.
6. **Bounded vector surfaces (`canvas.rs`).** `ViewNode::Canvas2D` refuses dimensions outside `1..=1024` or more than 2,048 commands, caps cell placement at 48 columns by 12 rows and caches one `Arc<Pixmap>` per `(node, columns, rows)`. Keep a Unicode preview beneath Kitty images. The raster renderer uses half blocks in color and shades by brightness in monochrome.

7. **Session layout.** `workspace::SessionLayout` places session titles, activity, summaries, hit targets and Kitty icons. Below 100 columns, detail replaces the list. Above the breakpoint, arrow keys follow visible rows and columns while j/k keep reading order. Keep the prompt below the reader and tabs above the title.

## Keybinding and input conventions

Use the most specific visible control first. A menu or app picker owns its arrows, Enter and Escape. Only activate the displayed choice. A text editor owns caret movement and pasted text. Escape leaves a reply without sending it. In a wide session grid Tab moves between reply and grid, and `i` opens a reply directly. In a narrow list Enter opens detail and Escape returns to the list.

Keep the selected session and draft through reflow. Within a running TUI preserve text, caret and undo when leaving a new prompt or switching between live sessions. Bind replies and outstanding deliveries to their original live session, clear them if it ends or is replaced, and require a fresh target before sending. Never focus a different reply on return.

Arrow keys follow the rendered grid, including the preferred column through short rows. Use `scroll::position` for vertical selectors with bounded arrows and Home/End. Side-by-side panes can also use left/right. Keep Tab available for stacked panes. Show relevant controls with the selection, including at the narrow breakpoint.

Keep a separate `scroll::ListOffset` for each scrollable list. Wheel and page gestures move the first visible row immediately. Arrow keys and clicks reveal the selection with minimum movement. Use the painted offset for pointer targets, preview icons and page boundaries. Check the first visible row in tests as well as the selected item.

- **Shared intent resolution.** General navigation, tab switches, search, composer entry, and dismissal route through `vapor_app_core::resolve_key_intent(&KeyStroke { ... })` in `TuiState::handle_modified_key`.
- **Consistent escape and quit semantics.** `Esc` returns from detail views, overlays, search, context menus, and the composer. `q` quits from normal workspace mode. `Ctrl-C` sets `should_quit` outside active voice recording (and pauses recording while keeping dictated words).
- **Voice-first event order in the composer.** `lib.rs::handle_event` passes composer key and paste events to `voice_key` / `voice_paste` before `handle_modified_key`. Only voice reads releases. All terminal event loops use `scroll::navigable_event` to accept presses and repeats of unmodified arrows, Page Up, Page Down, Home and End. Holding a command or confirmation key must not repeat an action.
- **No gesture sends a prompt silently.** Dictation inserts text into `state.draft` as one undoable edit. `Enter` finishes active dictation before sending. If Rex may have started the session, reopening the draft keeps `Enter` blocked for that revision. Check Rex before using `Ctrl+R` to retry.
- **Shortcut label parity.** Keep footer labels in the same order as the active actions, render them through `ui::shortcut_rows`, and derive Mission controls from `TuiState::mission_controls()` so the footer and reducer never diverge.
- **Draft-only lens transforms.** `F3` (`composer.trim`), `F4` (`composer.quote`), and `F5` (`composer.bullets`) run locally in Rust (`workspace::DRAFT_ACTIONS`); plugin JavaScript never receives the draft text.
- **Modified mouse events belong to the terminal.** `TuiState::handle_mouse` ignores any `MouseEvent` with non-empty modifiers so native terminal selection and hyperlinks keep working.

## Rendering hot-path rules

- **No blocking I/O on the terminal thread.** `run_tui_with_updates` polls input at `tick_rate` (default 250 ms) and refreshes snapshots at `refresh_interval` (default 2 s), skipping daemon refreshes while `state.voice.recording()` is true. All network and daemon work happens through `TuiAction` callbacks or background update channels.
- **Synchronized frames.** `render_synchronized_frame` wraps every draw, OSC 8 write, and Kitty overlay update in DEC Mode 2026 (`graphics::SYNC_BEGIN` / `graphics::SYNC_END`).
- **Monochrome frames.** Any nonempty `NO_COLOR` value, including `0`, keeps terminal text in the person's default colors and disables automatic Kitty images. `vapor tui --graphics` and `g` can enable images separately. Use `ui::finish_frame` once per viewport before Ratatui computes the diff. It maps palette roles to text attributes. Only raster drawing may turn pixels into shade glyphs.
- **Diff Kitty overlays before emitting.** `Overlay::changes` reuses unchanged images when their placement moves within the same viewport. Transmit visible images again after a resize clears the screen, even when their coordinates stay the same. Free only IDs allocated by this process. Paint labels and cell previews underneath so a terminal that ignores Kitty commands still shows useful content.
- **Cache wrapped line indices.** `forum_thread::ThreadView`, `document::Document`, and `canvas::CanvasCache` cache width-dependent layout so idle ticks and scroll events visit only visible rows instead of re-wrapping full transcripts.
- **Terminal restoration on exit and external editor handoff.** `TerminalGuard` restores raw mode, alternate screen, mouse capture, bracketed paste, keyboard enhancement flags, and Kitty graphics on drop. `Ctrl-G` drops `TerminalGuard`, runs `external_editor::edit`, re-enters `TerminalGuard`, clears cached overlays, and forces `terminal.clear()`.

## Verification and `vlint` walks

Run targeted Rust tests during iteration.

```bash
cargo test -p vapor-tui
cargo test -p vapor-tui --test tui_render
cargo test -p vapor-tui --test session_journey
cargo test -p vapor-tui --test proptest_tui
```

`vapor-tui` uses headless `ratatui::TestBackend` snapshots, `proptest` fuzzing (`tests/proptest_tui.rs` covers resize, key sequences, Kitty APC chunking, and OSC 8 safety), and `vapor-sim` chaos snapshots. Do not add TLA+, Lean 4, or Kani proofs for this crate.

Replay terminal journeys with the pinned `vlint` package (SVGs are written to `.vlint/walks/` only when `VLINT_WALK_DIR` or `RA_WALK_DIR` is set):

```bash
bunx --package https://github.com/vaportown/vlint/releases/download/v0.10.0/vaportown-vlint-0.10.0.tgz vlint map --summary
bunx --package https://github.com/vaportown/vlint/releases/download/v0.10.0/vaportown-vlint-0.10.0.tgz vlint walk find-session
```

Use `vlint walk pin-browser-tab` to inspect the selected Browser tab and its neighboring tabs at two widths. The root instructions describe how to verify its receipt against the Swift client.

For a native terminal on macOS, Linux or Windows, run `cargo build --locked -p vapor -p vapor-plugin-host` and `vlint walk launch-terminal`. To check an extracted package, set `VAPOR_TERMINAL_BINARIES` to its directory. The fixture needs a PTY or ConPTY and private loopback access. It clears inherited credentials and uses a disposable home. Windows CI runs the same fixture against its extracted preview.

With `just` 1.29 or later, run every journey that names `vapor-tui` in its replay command, or select goals by name.

```bash
just vlint-walks
just vlint-walks keyboard-focus
just vlint-walks browse-directory
just vlint-walks terminal-monochrome
just vlint-walks native-apps inspect-pool
just vlint-walks find-session inspect-pool read-forum
just vlint-walks find-session terminal-pointer steer-mission scroll-terminal review-sessions
```

Run `just vlint-walks keyboard-focus` to check the shortcuts that disappear from a short footer. Click `? Keys` or press `?` or `F1` in a workspace. Wheel, page and drag to the last line, resize, then press `Esc`. Check the same selection, reply and saved prompt on return. Press `v` to focus an app tab and `?` to read the panel shortcuts. Try Delete during the guide and immediately after Escape, then type `?` in the tab title. The guide reuses the original turn reader. It owns input until closed and clears pointer targets, Kitty images and OSC 8 links. Editors keep `?` as text.

Use `just vlint-walks terminal-monochrome` to inspect Pool selection, the moving scroll thumb, chart shading and typed block characters at narrow widths. This headless journey uses synthetic data and needs no graphics terminal.

Run `just vlint-walks native-apps inspect-pool` to check local app pins and quota gauges. Open a session, press `+`, then choose Custom apps. Try pinning Books after a second visit has changed the library. Reload the choices with `r`, choose Books, and check that the shared tab has a generic title and opens the local installation. In Pool, check both percentages and their gauges at 30 columns. These headless walks use temporary app libraries and synthetic accounts.

Run `just vlint-walks browse-directory` to open Drafts at 30 columns, read a note, and use Escape twice to return to the selected folder at 128 columns. Check the PNG fallback, focus loss, withdrawn access and paging. A fresh read restores each parent by handle. The terminal labels previews limited to the first 64 KiB. These headless checks use synthetic content and need no installed host.

Use `just vlint-walks read-forum` for an illustrated post. At 30 columns, press f for the full thread and F8 to select another image. Tab shows the source. Press i in the formatted view, check the file ID and digest, then press Enter to load that PNG. Try Esc during loading and r after losing access. Check that opening a saved citation with l and returning with b preserves the image choice. The replay uses synthetic local files and a headless terminal.

Use `just vlint-walks find-session` for two identically titled Music takes. Check the take number and credits after Left and Right, then try a failed project export and a stale click. At 30 columns keep all four actions visible. The focused keys are Enter for playback, s for a project, w for audio and l for a player link saved to a new text file.

Use `just vlint-walks find-session` for meeting notes. At 30 columns, check the F3 confirmation, hour timer and finish key. Lose the recorder, reopen it with a fresh confirmation and check that only confirmed words appear. Run `cargo test -p vapor-tui --lib --test session_journey -- meeting` for the bounded pipe and draft tests. Both use synthetic input on a headless runner without a microphone or model.

Use `just vlint-walks find-session` to inspect Missions and sessions together at 30 and 120 columns. Press Up from the first session, then Enter for Mission detail and Escape to return. Replace the Mission with the same ID on another host and click the old row. Select the new row explicitly. From a kept Mission, replace the active wrapper and verify that the session shortcut disappears. These checks run headlessly on synthetic data. The packaged person-only replay uses `scripts/test-selection-disclosure.py --person-cli` inside the Linux release job's private network namespace.

Run `just vlint-walks find-session` to read a session across a switch. Check the active Codex result at 100 columns. Move left twice and expand the earlier Claude turns at 32 columns. Check that x cannot open the active conversation's original and that revoking the earlier conversation closes the reader. The test uses synthetic responses in a headless terminal.

In the same headless replay, inspect the five attachments at 30 columns. Use c to read the full audio caption, End to reach the final cue and Escape to return to the previous line. Use [ and ] to move between items. Only s saves a copy. Check the page number on the saved Links reference and the address on the web reference. No network, display or dedicated runner is needed.

Run `just vlint-walks find-session` to follow activity while reading an older chapter. Check Approval at 30 columns and 8 rows, then open the second turn and widen to 128 columns. The status line should track the same session. Withdrawing summary access closes the reader.

Run `just vlint-walks steer-mission` to open a daily report at 30 columns. Check its schedule, fuel balance and newest result, then start a question. After a pause and a resize, the corrected result should appear with the question still unsent. The same walk shows a fuel debt and an ended Mission. In the synthetic edit steps, Ctrl+E shows the data and cost limit, Ctrl+P requests a preview, and Ctrl+S saves only after all values are visible. Check that a revision change closes the review and Escape restores the draft. This terminal walk uses a simulated receipt without a provider or dedicated runner.

Run `just vlint-walks keep-terminal-mission` to review a live session with `F8 Keep Mission` and send a new prompt with `F8 Kept Mission`. Check the host, session and Mission before confirming with `Ctrl+S`. A changed Mission needs a fresh choice. A lost reply offers the same request for retry. Escape keeps an unsent prompt. The headless walk uses synthetic session data at 30 and 128 columns. Run `cargo test -p vapor --lib command::conversation::kept` to check the local requests against a loopback fixture.

The last command checks grid reflow, replies, attachments, shared tabs and Mission conversations. Use `just vlint-walks scroll-terminal` to replay wheel input, page keys, resizing and returning from a later Forum page. These journeys use synthetic data with the terminal renderer and run headlessly on a regular machine. Rebuild `session_journey` after editing `vlint.journeys.json` because the tests embed the map.

Run `vlint walk review-session-app` to inspect a suggested private app at 30 and 80 columns. Check the complete field list, canceled review, recovery when a saved copy loses its pin acknowledgement, and removal in a second window. Use `vlint walk propose-session-app` as described in the root instructions to verify the enrolled CLI.

The first command includes `first-run` and `native-apps`. For `mission-lifecycle` and `trail-budget`, [build the CLI and daemon and stage Trail](../../AGENTS.md#terminal-session-replays-and-ui-token-generation) before running `vlint walk --all`.
