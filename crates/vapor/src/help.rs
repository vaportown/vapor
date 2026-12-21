// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

/// Root help. It names commands, flags, and placeholders by their glossary names only;
/// the retired names in `crate::compat::aliases` keep working without being listed.
///
/// spec[impl naming.compat.help]
/// spec[impl naming.harness.sense]
/// spec[impl naming.session.sense]
pub fn help_text() -> String {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    format!(
        "\
vapor {VERSION} · subscription router and in-place PTY swap wrapper

USAGE:
  vapor                                   Launch the interactive TUI
  vapor tui [--no-graphics | --graphics]  Launch the interactive TUI with a graphics override
  vapor tui --directory                  Preview this folder and its children for one visit
      In the prompt, F2 dictates through Vapor for Mac: press it to listen and again to pause,
      and the words go in at each pause. Type /voice hold to talk while holding Space, or
      /voice tap to start and pause with Space on an empty prompt. Speech becomes text on
      this Mac; Escape pauses and keeps the words, and only Enter sends. More:
      https://github.com/vaportown/vapor/blob/main/docs/voice.md
  vapor claude [--session <session-id>] [--no-auto-approve] [--no-auto-continue]
        [--no-auto-followup] [--no-primer] [--approvals <auto|review|off>] [args...]
  vapor codex [--session <session-id>] [--no-auto-approve] [--no-auto-continue]
        [--no-auto-followup] [--no-primer] [--approvals <auto|review|off>] [args...]
  vapor agy [--session <session-id>] [--no-auto-approve] [--no-auto-continue]
        [--no-auto-followup] [--no-primer] [--approvals <auto|review|off>] [args...]
      Each command starts the client you named. Run `vapor harness ls` to check
      which harnesses are ready. A running session can switch clients at a usage limit.
      By default a wrapped session answers the client's launch question about working in
      the folder it was started in, and retries a turn that died of a transient API error.
      A Claude conversation resumed on another harness is copied to it when Claude asks,
      and only to the login that harness's profile is signed in to.
      The launch question is left to you once you have typed into the client, and the copy
      question once you type while it is on screen. Switch the questions off with
      --no-auto-approve or VAPOR_AUTO_APPROVE=0, retries with --no-auto-continue or
      VAPOR_AUTO_CONTINUE=0, and automatic follow-ups with --no-auto-followup or
      VAPOR_AUTO_FOLLOWUP=0.
      At a usage limit the session moves to a harness with room, even one of another
      provider. When none has room, it answers Claude's limit menu with its choice to wait
      here. Vapor checks for new capacity while it waits for the next reset.
      Each client also gets the primer, a short note on working in a Vapor session that
      points the agent at `vapor guide`. Switch it off with --no-primer or VAPOR_PRIMER=0.
      When the client asks permission to run a command, edit a file or fetch a page,
      --approvals auto has a judge on one of your other harnesses decide, and allows it
      once when the judge does; review asks you, with what the judge would do; off
      asks you without a judge. Under --approvals auto, Vapor can also inspect a finished
      response at an idle prompt and send a follow-up when reasonable requested work
      remains. Set it in ~/.config/vapor/approvals.json or VAPOR_APPROVALS.
  vapor opencode [--auto | --choice <tier> | --min-terminal-score <percent>
        | --model <organization/model> | --local [model]]
      On macOS or Linux, choose local Ollama or OpenRouter.
      OpenRouter bills per request. You review tools in OpenCode.
      These sessions run outside the subscription pool.
  vapor opencode status [--json]          Check setup, pending reviews, and defaults
  vapor opencode benchmarks [--json]      Compare published benchmarks and run settings
  vapor opencode setup [login|auto|credits|local]   Request setup in a separate terminal
  vapor opencode install | login | logout | models   Set up OpenCode and connect OpenRouter
  vapor opencode usage | credits | budget <USD|off> | resolve   Manage credits and weekly spending
  vapor agent <claude|codex|agy> --stdio   Answer one app request on the selected provider
  vapor dispatch --choice <auto|frontier|standard|light|family> [--ultra] [--prompt-stdin] [--json] [--host <host-id>] [--request-id <id> [--check-receipt]] [--project <p>] [--cwd <dir>] [-- <prompt...>]
  vapor dispatch --provider <claude|codex|agy> --host <host-id> --request-id <id> [--check-receipt] --prompt-stdin [--json] [--project <p>] [--cwd <dir>]
      --person-prompt marks a new prompt you wrote. Requires --host and --prompt-stdin.
  vapor dispatch [--host <host-id>] [--project <p>] [--cwd <dir>] [--provider <claude|codex|agy>] <prompt...>
  vapor guide                             Print the reference for agents in a Vapor session
  vapor field feedback (enroll|coverage|export|offer|grade) --stdin   Manage optional local retrieval feedback
  vapor field quotes (prepare|save|search|forget) --stdin   Manage personal selections on this host
  vapor field memory (grant|revoke|write|read) --stdin   Manage access, observations, and claims
  vapor field app inspect FILE                         Preview a signed app with sample records
  vapor field memory search --stdin [--markdown | --app FILE --digest SHA256]   Search exact Field revisions
  vapor field selection (prepare|confirm|status|cancel) --stdin   Review a disclosure to an existing session
  vapor field fuel-marks (prepare|save|status|search|forget) --stdin   Manage reviewed Fuel points in Field
  vapor history prompts --query-stdin     Search private prompts on this host
  vapor history import --after SECONDS    Preview local prompt history imports
  vapor history embed --next-batch        Prepare local prompts for search by meaning
  vapor notes save|read|list|library|forget --json-stdin  Manage private notes and transcripts
  vapor links save|read|list|search|choices|edit|keep|forget --json-stdin
  vapor links import-pdf --json-stdin               Extract local PDF pages with pdftotext
  vapor links status|on|off [--json-stdin]           Manage saving from replies or your writing
  vapor panel read [--json-stdin] | set --json-stdin   Read or arrange conversation tabs
  vapor panel context                                  Read this session's panel, project and title
  vapor history auto-summaries (check|status|models|off|on --source claude|all --daily-fuel N --turn-fuel N [--model MODEL] [--effort LEVEL] [--if-host ID --if-revision N [--fallbacks LIST|none]])
    LIST is a comma-separated subset of codex,agy,opencode in that order. Use --source all --model sonnet --effort low.
    Approved helpers can read new turns when Sonnet is busy. Subscription fuel limits are estimates. OpenCode uses local Ollama.
  vapor history chapters --query-stdin    Read chapters for a local session
  vapor history turn --query-stdin        Open a local reply and its attachment list
  vapor history attachment --query-stdin  Read one attachment from a verified turn
  vapor history session-summaries --query-stdin  Read the latest chapter and turn for local sessions
  vapor routing --help                    Choose models for your work
  vapor mission --help                    Create and steer a project Mission
  vapor event ls | show | tail | types    Read what happened on this host, in order
  vapor backup --help                     Back up, verify, and recover local data
  vapor files --help                      Add, read, and restore local files
  vapor sync --help                       Inspect the local queue and recover edits
  vapor trigger --help                    Run actions when events happen on this host
  vapor notification --help               Read and answer what needs you on this host
  vapor presence [wait --until available] Check whether the person is free before you interrupt
  vapor attention take --for <purpose>    Wait for your turn to interrupt the person
  vapor ask <question...>                 From a session: ask the person and wait for the answer
  vapor report <title...> [--problem]     From a session: leave the person a report
  vapor land [<number|url>] [--no-merge] [--wait]  Watch checks. Use --no-merge to skip merging, or --wait to wait.
  vapor msg send|reply --help             Ask a question or reply to another session on this host
  vapor prs list|track|untrack|sweep      Follow a review or request a reminder after it merges
  vapor forum post --json-stdin           Publish in this session’s project. Reuse request_id on retry
  vapor forum show post/<id>              Read an attributed Forum post on its host
  vapor forum start post/<id> --json-stdin  Start a session in the confirmed Forum project
  vapor trail [ARGS...]                   Run Vapor Trail on this machine
  vapor trail advise --provider <codex|claude|agy> --fuel <amount> [--model ID]
  vapor sessions                                 List sessions and local Missions
  vapor fuel view --help                         Review and read a host Fuel chart
  vapor workflow list                     List bundled workflows and their pinned links
  vapor sessions approve --help                  Read or change Vapor Approve for one session
  vapor sessions view --help                     Review sources or open a saved Sessions view
  vapor sessions resume [<session-id>... | <conversation-id>... | --all]
      Resume Claude sessions lost to a crash or reboot, in their own Rex panes, where they
      stopped. With no argument, list the sessions that can be resumed.
      A Claude conversation id opens a conversation started outside Vapor in its own Rex
      pane: the newest copy any Claude harness profile or ~/.claude keeps, in the folder
      its transcript last recorded. Exit any client that runs it first.
      Set VAPOR_HOST_ID to select a paired host when two hosts advertise the same session ID.
      For Codex, exit the client first. Run codex resume <conversation-id> in the original
      Codex profile with the ID from Codex.
  vapor harness ls
  vapor harness add [--id <id>] --provider <claude|codex|agy> [--label <label>] [--config-dir <dir>] [--host <host>] [--email <email>] [--browser-profile <profile>]
  vapor harness import
  vapor harness status
  vapor harness health [--provider <claude|codex|agy>] [--json]
      Compare per-harness reliability, latency, 7-day fuel yield, and the active pool fuel horizon.
  vapor harness resets [--harness <harness-id>] [--since <days>] [--json]
      List usage window resets and reached limits per harness for the last 30 days (up to 400),
      with how early each reset came and the average use before it.
  vapor harness switch <harness-id>
      Switch a host-exclusive login harness (such as Antigravity) to <harness-id> through its
      Vapor Browser profile after active sessions on the slot finish.
  vapor harness hold <harness-id> [--reason <reason>] [--until <time>]
  vapor harness unhold <harness-id>
  vapor harness rm <harness-id> [--force]
  vapor harness claim-reset <harness-id>
  vapor harness renew <harness-id>
      Renew a Claude Code sign-in before it expires: Vapor runs `claude auth login`,
      opens the authorize page in the harness's Vapor Browser profile, and clicks
      Authorize when the page shows the harness's own email. Vapor does this on its
      own within 3 days of expiry, and opens a notification when it cannot. More:
      https://github.com/vaportown/vapor/blob/main/docs/harness-sign-in.md
  vapor daemon install [--listen 127.0.0.1:7845] [--state ~/.config/vapor/pool.json] [--force]
                       [--relay-content | --no-relay-content]
  vapor daemon start | restart [--force] | stop | uninstall | status
      macOS LaunchAgent, or a systemd user service on Linux. Restart needs --force if
      sessions or jobs are active or the managed service cannot confirm it is idle.
      On a linked host the service shares status through Cloud Relay. --relay-content
      also lets the relay read live prompts and paths, which remote dispatch, Forum
      answers, and Mission steering need. --no-relay-content returns to status only.
      A reinstall keeps content sharing only for the same Vapor sign-in, relay, and host.
  vapor update [--check] [--channel stable|beta] [--version X] [--yes] | --rollback
      Install the newest signed release beside this one and switch to it (alias: self-update)
  vapor login [--url https://vapor.town]
  vapor logout
  vapor cloud status
  vapor cloud link --json-stdin
  vapor cloud unlink --json-stdin
  vapor plugin ls                         Plugins and built-ins, with each one's last error
  vapor plugin test <name>
  vapor plugin reload                     Reread the plugins folder now
  vapor plugin new <name> [--capability name_task | --events a,b] [--force]
  vapor plugin inspect <file.vpkg> <publisher-public-key>
  vapor plugin registry list
  vapor plugin registry preview <id> <version> <sha256>
  vapor plugin registry install <id> <version> <sha256> <approval-token> --approve
  vapor plugin install <file.vpkg> <publisher-public-key> [--approve]
  vapor plugin eject session-namer [--force]
      Write an editable copy of the built-in session namer into
      ~/.config/vapor/plugins/session-namer/. See docs/extensions.md.
  vapor rex status
  vapor rex arrange --stdin
      Apply the local Sessions grid order to verified panes in each Rex window.
  vapor rex recovery on [--continue]
      Reopen saved conversations when Rex restarts. Add the printed rule to Rex's init.lua.
      With --continue, ask a client to finish a turn interrupted while it was working.
  vapor rex recovery off
      Revoke saved recoveries and stop recording new ones.
  vapor search <query> [--project <name>]
  vapor index-media <PNG, JPEG or mono 16 kHz WAV file> [--project <name>]
  vapor describe fact [--json]              List local fact kinds and their evidence
  vapor facts [--json]                      Find setup commands on this machine
  vapor health [--json]                     Inspect local performance and interruptions
  vapor health development on|off           Record local measurements or clear them
  vapor host health [--json]                Sample this machine
  vapor host health record --count N [--every-ms M]
  vapor doctor [--json]
  vapor doctor codex [--json]              Check for the Codex helper without running it
  vapor telemetry [status | enable | disable | reset]
      Usage data and crash reports, on by default in release builds after a one-time
      notice. Off with `vapor telemetry disable`, DO_NOT_TRACK=1, or CI. See README.
  vapor completions <bash|zsh|fish>         Print shell completion script for bash, zsh, or fish
  vapor --help | --version

ENVIRONMENT:
  VAPOR_DAEMON_URL   vapord URL (default: http://127.0.0.1:7845, or unix:///path/to/vapord.sock)
  VAPOR_BROWSER_URL  vapor-browser URL (default: http://127.0.0.1:7846)"
    )
}
