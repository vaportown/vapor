// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

/// Root help. It names commands, flags, and placeholders by their glossary names only;
/// the retired names in `crate::compat::aliases` keep working without being listed.
///
pub fn help_text() -> String {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    format!(
        "\
vapor {VERSION} · subscription router and in-place PTY swap wrapper

USAGE:
  vapor [--here]                          Open Vapor's screen
      In Rex it has a group of its own, and `vapor` goes there from every pane. With
      --here it opens in this pane.
  vapor tui [--no-graphics | --graphics]  Launch the interactive TUI with a graphics override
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
  vapor opencode [--model <organization/model> | --local [model]]
      On macOS or Linux, choose local Ollama or OpenRouter.
      OpenRouter bills per request. You review tools in OpenCode.
      These sessions run outside the subscription pool.
  vapor opencode status [--json]          Check setup, pending reviews, and defaults
  vapor opencode setup [login|credits|local]   Request setup in a separate terminal
  vapor opencode install | login | logout | models   Set up OpenCode and connect OpenRouter
  vapor opencode usage | credits | budget <USD|off> | resolve   Manage credits and weekly spending
  vapor dispatch --choice <auto|frontier|standard|light|family> [--ultra] [--prompt-stdin] [--json] [--host <host-id>] [--request-id <id> [--check-receipt]] [--project <p>] [--cwd <dir>] [-- <prompt...>]
  vapor dispatch --provider <claude|codex|agy> --host <host-id> --request-id <id> [--check-receipt] --prompt-stdin [--json] [--project <p>] [--cwd <dir>]
      --person-prompt marks a new prompt you wrote. Requires --host and --prompt-stdin.
  vapor dispatch [--host <host-id>] [--project <p>] [--cwd <dir>] [--provider <claude|codex|agy>] <prompt...>
  vapor guide                             Print the reference for agents in a Vapor session
  vapor ask <question...>                 From a session: ask the person and wait for the answer
  vapor report <title...> [--problem]     From a session: leave the person a report
  vapor notification --help               Read and answer what needs you on this host
  vapor msg send|reply --help             Ask a question or reply to another session on this host
  vapor land [<number|url>] [--no-merge] [--wait]  Watch checks. Use --no-merge to skip merging, or --wait to wait.
  vapor prs list|track|untrack|sweep      Follow a review or request a reminder after it merges
  vapor mission --help                    Keep a piece of work going until it is done
  vapor search <query> [--project <name>]  Search session titles and summaries
  vapor event ls | show | tail | types    Read what happened on this host, in order
  vapor history auto-summaries (check|status|models|off|on --source claude|all --daily-fuel N --turn-fuel N [--model MODEL] [--effort LEVEL] [--if-host ID --if-revision N [--fallbacks LIST|none]])
    LIST is a comma-separated subset of codex,agy,opencode in that order. Use --source all --model sonnet --effort low.
    Approved helpers can read new turns when Sonnet is busy. Subscription fuel limits are estimates. OpenCode uses local Ollama.
  vapor history chapters --query-stdin    Read chapters for a local session
  vapor history session-summaries --query-stdin  Read the latest chapter and turn for local sessions
  vapor trail [ARGS...]                   Run Vapor Trail on this machine
  vapor trail advise --provider <codex|claude|agy> --fuel <amount> [--model ID]
  vapor sessions                          List sessions and local Missions
  vapor sessions approve --help                  Read or change Vapor Approve for one session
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
  vapor harness login <claude|codex|antigravity|harness-id>
                                          Add a login, or sign in to one again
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
      also lets the relay read live prompts and paths, which remote dispatch and
      Mission steering need. --no-relay-content returns to status only.
      A reinstall keeps content sharing only for the same Vapor sign-in, relay, and host.
  vapor update [--check] [--channel stable|beta] [--version X] [--yes] | --rollback
      Install the newest signed release beside this one and switch to it (alias: self-update)
  vapor rex status
  vapor rex key                           Print the lines that make Cmd+J go to the screen
  vapor rex open                          Open the screen in Rex, and print its group's ID
  vapor rex recovery on [--continue]
      Reopen saved conversations when Rex restarts. Add the printed rule to Rex's init.lua.
      With --continue, ask a client to finish a turn interrupted while it was working.
  vapor rex recovery off
      Revoke saved recoveries and stop recording new ones.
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
