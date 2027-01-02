// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

/// Root help. It names commands, flags, and placeholders by their glossary names only;
/// the retired names in `crate::compat::aliases` keep working without being listed.
///
pub fn help_text() -> String {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    // The documentation checker reads setting names from the usage lines.
    let switches = crate::completions::switches()
        .chunks(2)
        .map(|names| format!("  vapor settings {} [<on|off>] [--json]", names.join("|")))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "\
vapor {VERSION} · coding sessions and missions in Rex

USAGE:
  vapor [--here]                          Open Vapor's screen
      Vapor opens its own group in Rex. Use --here to stay in this terminal,
      including over SSH.
  vapor desktop                           Open a Mac or Linux window
  vapor claude [--here] [--session <session-id>] [--no-auto-approve] [--no-auto-continue]
        [--no-auto-followup] [--no-primer] [--approvals <auto|review|off>] [args...]
  vapor codex [--here] [--session <session-id>] [--no-auto-approve] [--no-auto-continue]
        [--no-auto-followup] [--no-primer] [--approvals <auto|review|off>] [args...]
  vapor agy [--here] [--session <session-id>] [--no-auto-approve] [--no-auto-continue]
        [--no-auto-followup] [--no-primer] [--approvals <auto|review|off>] [args...]
  vapor grok [--here] [--session <session-id>] [--no-primer] [--model <id>] [--effort <level>]
        [--resume <uuid>] [--] [prompt]
      Start a subscription session in this Rex pane or, from another local
      terminal, in a new Rex tab in the same folder. Use --here to stay here or
      to work over SSH. Commands such as `vapor claude -p` run where you type them.
      Run `vapor harness ls` to see which logins are ready. At a usage limit, Vapor
      can claim a free reset or switch logins in the same pane. With switching off,
      the session waits for its own login. With switching on, Vapor can copy a
      Claude conversation to the new login. If you type while Claude asks about
      the copy, Vapor leaves the answer to you.
      Grok Build 2 uses grok-5-beta when your login lists it, otherwise grok-4.7.
      Use --model to require that release. Both take low, medium, or high effort.
      Use xhigh on 4.7 or max on 5 Beta if your plan allows it. Grok requires
      room on your plan and additional usage off or capped at $1 a month or less.
      Answer permission requests in its terminal.
      With --approvals auto, the client, a fixed rule, or a model can approve
      a request once. With --approvals review, you decide with the judge's
      advice. With --approvals off, you decide alone. Both review and off
      also stop follow-ups for this session.
      Set the mode in ~/.config/vapor/approvals.json or VAPOR_APPROVALS.
      For one session, --no-auto-approve or VAPOR_AUTO_APPROVE=0 leaves permission,
      folder, and copy questions to you. It also stops follow-ups.
      Use --no-auto-continue or VAPOR_AUTO_CONTINUE=0 to stop retries and follow-ups.
      To keep retries and skip follow-ups after a finished answer, use
      --no-auto-followup or VAPOR_AUTO_FOLLOWUP=0.
      Use --no-primer or VAPOR_PRIMER=0 to omit the note pointing to `vapor guide`.
  vapor connections [here | list | show <name>] [--json]
  vapor connections add                   Set up an API or cloud connection
  vapor connections add <name> --source <source> --payer <label> --model <id> [options]
  vapor connections default <name>        Remember a connection for its client
  vapor connections forget <codex|claude|agy>  Remove your choice for one client
  vapor connections bind <name> [folder] | unbind [folder] | remove <name>
  vapor codex [--connection <name> | --subscription] [prompt]
  vapor claude [--connection <name> | --subscription] [prompt]
  vapor agy [--connection <name> | --subscription] [prompt]
      Run 'vapor connections here' to check each client offline. Use 'add'
      for guided setup or 'vapor connections --help' for source options.
      Enter a variable name only. Keep the key outside Vapor.
      A connection runs in this terminal. You handle approvals and retries.
      Your provider may bill each request. A default applies across folders.
      For one start, choose a connection or use --subscription for a login.
      A folder rule or your administrator can require a connection.
  vapor settings [--json]
  vapor settings model-quality [<best|balanced>] [--json]
{switches}
      See or change what Vapor does by itself. Run outside an agent session.
      Read one setting with `vapor settings claim-resets`. To leave free resets
      for you to claim, run `vapor settings claim-resets off`.
      Switches apply to open sessions too. A client that already runs its own
      reviewer keeps it until it exits. Default effort applies to new sessions
      unless you saved an effort for that model. --json prints the whole list.
      Choose subscription models in Settings > New sessions or under [defaults]
      in ~/.config/vapor/config.toml. Connections use their own models.
  vapor local [status [--json]]           Check Ollama, host memory, disk, and local models
  vapor local setup [--model <tag>] [--yes]  Guided Ollama and open model setup
  vapor local models [--json]             List curated and installed local Ollama models
  vapor local pull <model>                Download an offline Ollama model
  vapor local use <model> [--hints] [--summaries]  Save an installed local Ollama model
  vapor local warm [<model>]              Load the local model into Ollama memory
  vapor local off                         Turn off local model hints and summaries
  vapor opencode [--here] [--no-zdr] [--auto | --approvals <auto|review|off>] [--no-auto-approve] [--no-auto-continue]
        [--model <organization/model> | --local [model]]
      On macOS or Linux, choose local Ollama or OpenRouter.
      OpenRouter bills per request within your weekly allowance and enables Zero
      Data Retention by default (pass --no-zdr to allow other hosts). OpenCode
      follows your approval and continuation settings. Muse Glimmer 1.5 and
      OpenRouter models outside the suggestions ask before using tools unless
      you choose --auto. These sessions run outside the subscription pool.
  vapor opencode status [--json]          Check installation and OpenRouter setup
  vapor opencode setup [login|credits|local]   Request setup in a separate terminal
  vapor opencode install | login | logout      Set up OpenCode and connect OpenRouter
  vapor opencode models [query] [--all] [--no-zdr] [--max-price <USD|off>] [--min-bench <0-100>] [--open-weight]
      List suggestions or search OpenRouter. A full model ID skips the default search filters.
  vapor opencode usage | credits | budget <USD|off> | resolve   Manage credits and weekly spending
  vapor dispatch [--host <host-id>] [--project <p>] [--cwd <dir>] [--provider <claude|codex|agy|grok>] <prompt...>
  vapor dispatch --choice <choice> [--ultra] [--json] [--host <host-id>] [--project <p>] [--cwd <dir>] (--prompt-stdin | -- <prompt...>)
  vapor dispatch --host <host-id> --request-id <id> [--check-receipt] --prompt-stdin [--json] [--project <p>] [--cwd <dir>]
      Start a session on this computer. Use the first form inside an agent session.
      Outside a session, --choice takes auto, frontier, standard, light, or
      a model name such as opus.
      For a receipt, use the local host ID and 32 lowercase hexadecimal digits
      for --request-id. Add --provider or --choice to select a client or model.
      --check-receipt checks an earlier request without starting a session.
      --person-prompt marks a new prompt you wrote. It requires --host and --prompt-stdin.
  vapor guide                             Print the reference for agents in a Vapor session
  vapor ask <question...>                 From a session: ask the person and wait for the answer
  vapor notification --help               Read and answer what needs you on this host
  vapor msg send|reply|status|read --help Message another session or check delivery on this host
  vapor land [<number|url>] [--no-merge | --merge] [--wait]
      Watch checks by default. Add --wait for the result in this terminal.
      After review and permission, use --merge with the full pull request URL.
  vapor land preference <url>            Check the base, head, and saved stopping point
  vapor prs list|track|untrack|sweep      Follow a review or request a reminder after it merges
  vapor prs revivals [--json]             Read pending reminders after a session ends
  vapor monitor add|ls|show|done|rm       Wake an open session on a timer or GitHub run
  vapor mission --help                    Keep work going after the session closes
  vapor guidance [--help]                 Read standing instructions for this project
  vapor work [--help]                     See what blocks a request and what can move ahead
  vapor field [--help]                    Read project decisions, replay checks, and reserve files
  vapor board [--help]                    Another name for vapor field
  vapor search <query> [--project <name>]  Search session titles and summaries
  vapor event ls | show | tail | types    Read what happened on this host, in order
  vapor history auto-summaries (check|status|models|off|on --source claude|all|including-grok --daily-fuel N --turn-fuel N [--model MODEL] [--effort LEVEL] [--if-host ID --if-revision N [--fallbacks LIST|none]])
      --source all covers Claude Code, Codex, and Antigravity sessions.
      --source including-grok adds Grok Build sessions.
      For backup writers, use either group with --model sonnet --effort low.
      Choose backups in order from codex,agy,opencode,deepseek-flash-zdr.
      They can read new turns when Sonnet is unavailable. The opencode backup
      uses local Ollama. On macOS, deepseek-flash-zdr sends excerpts to Cohere
      through OpenRouter and spends OpenCode credits. To keep the backups from
      Settings and add it, use --fallbacks codex,helium,deepseek-flash-zdr.
      Subscription fuel limits are estimates.
  vapor history chapters --query-stdin    Read chapters for a local session
  vapor history session-summaries --query-stdin  Read the latest chapter and turn for local sessions
  vapor grid [ARGS...]                    Queue commands with Vapor Grid (separate install)
  vapor trail [ARGS...]                   Run Vapor Trail on this machine
  vapor trail advise --provider <codex|claude|agy|grok> --fuel <amount> [--model ID]
  vapor sessions                          List sessions
  vapor sessions input --help             Read a conversation, reply, or check delivery
  vapor sessions approve --help           Read or change automatic approvals for one session
  vapor sessions resume [<session-id>... | <conversation-id>... | --all]
      Use an ID from `vapor sessions` to reopen a closed session from any client
      in Rex. If it has no saved conversation, find it in Closed on the Vapor
      screen to review its request before starting again.
      With no arguments, list only lost Claude sessions with a saved conversation.
      --all reopens just those sessions.
      You can also use a conversation ID that Vapor recorded, or a Claude
      conversation ID from outside Vapor. Exit any client running it first.
      For an outside Claude conversation, Vapor checks local Claude profiles
      and ~/.claude, then opens the newest copy in its last recorded folder.
  vapor harness ls
  vapor harness add [--id <id>] --provider <claude|codex|agy|grok> [--label <label>] [--config-dir <dir>] [--host <host>] [--email <email>] [--browser-profile <profile>]
      Give an email or a label. Without --id, Vapor uses the email address
      in --email or --label to make the ID. If the login already exists,
      --label changes its label.
  vapor harness import
  vapor harness status
      Show the last saved reading for each login.
  vapor harness refresh <claude|codex|agy|grok> [--json]
      Read usage for this client's local logins. A reading can show a blocked
      login. Exit 1 if a login has no new reading or the client has no logins.
  vapor harness health [--provider <claude|codex|agy|grok>] [--json]
      Compare recent errors, response times, and seven days of fuel use by login.
  vapor harness resets [--harness <harness-id>] [--since <days>] [--json]
      List resets and limits by login, including early resets and average use
      before a reset. The default is 30 days. Use --since for 1 to 400 days.
  vapor harness switch <harness-id>
      Switch the shared Antigravity login once its sessions finish.
      Vapor uses Vapor Browser if it needs to sign in.
  vapor harness unhold <harness-id>
      Resume a login paused in an earlier release. Run in your own terminal.
      Vapor handles usage limits automatically.
  vapor harness rm <harness-id> [--force]
  vapor harness claim-reset <harness-id>
  vapor harness login <claude|codex|antigravity|grok|harness-id> [--private] [--default]
      Add a login, or sign in to one again. Run in your own terminal.
      For Grok Build, use vapor harness login grok for each subscription.
      With Antigravity 1.6.7, --private keeps both logins ready. Antigravity
      stores the new sign-in in a folder only your user can open.
      Add --default to try it first for new Antigravity sessions. To choose
      a ready login, run vapor harness login <harness-id> --default.
  vapor harness renew <harness-id>
      On a Mac with Vapor Browser, renew a Claude Code sign-in before it expires.
      Vapor runs `claude auth login` and can click Authorize in the matching
      browser profile. With Renew sign-ins on, Vapor tries a week before the
      latest end date or a day before the earliest, whichever comes first.
      See the sign-in checks and requirements at
      https://github.com/vaportown/vapor/blob/main/docs/harness-sign-in.md
  vapor daemon install [--listen 127.0.0.1:7845] [--state ~/.config/vapor/pool.json] [--force]
  vapor daemon proxy [--save | --clear]
      Show the names saved for clients that start without a proxy. On macOS and Linux,
      --save copies proxy settings without credentials from your shell. --clear removes them.
  vapor daemon start | restart [--force] | stop | uninstall | status
      The daemon runs as a LaunchAgent on macOS or a systemd user service on Linux.
      Sessions keep running through a restart. If the daemon has jobs in progress
      or can't confirm it is idle, --force restarts it anyway and can interrupt those jobs.
  vapor update [--check] [--channel stable|beta] [--version X] [--yes] | --rollback
      Install a signed release. Use --check to look for updates without installing.
      --rollback undoes an update and pauses automatic installs.
  vapor agent setup                       Set up the local service and open Vapor in Rex
  vapor agent <claude|codex|agy> --stdio   Check a login and take one app request over pipes
  vapor rex status
  vapor rex key                           Print the lines that make Cmd+J go to the screen
  vapor rex open                          Open the screen in Rex, and print its group's ID
  vapor rex recovery on [--continue]
      Add the printed rule to Rex's init.lua and run `rex config reload`.
      New sessions can then reopen saved conversations when Rex restarts.
      With --continue, ask the client to finish an interrupted turn if retries are on.
  vapor rex recovery off
      Revoke saved recoveries and stop recording new ones.
  vapor shepherd check --scratch <size|unknown> --reserve <size> [--pending <size>] [--dir <folder>] [--json]
      Check disk space before a job. Use sizes such as 512MiB or 2GiB.
  vapor shepherd watch --reserve <size> --recover <size> [--dir <folder>] [--json]
      Watch one folder for low disk space. Choose a recovery threshold above the reserve.
  vapor shepherd reclaim [--worktrees] [--dry-run] [--dir <checkout>] [--idle 7d] [--json]
      Preview build caches or merged worktrees. Shepherd removes merged session worktrees after seven idle days.
  vapor shepherd reclaim --status [--json]  See automatic cleanup, custom schedules, and recent attempts
  vapor shepherd status [--json]          See your watch and its last reading
  vapor shepherd pause [--json]           Stop and forget the watch
  vapor shepherd mission [--enable]       Preview a health check or start it every two hours
  vapor shepherd sweep [--since 7d] [--stale 30m] [--dir <folder>] [--no-missions] [--json]
      Sweep sessions, Rex panes, worktrees, pull requests, and landings for lost or unmerged work.
  vapor shepherd sweep --github [--json]  Include open PRs you authored on GitHub.com
  vapor bug [--json]                      Print a link to a GitHub issue draft
  vapor presence network [--json]         Check the local network route
  vapor doctor [--json]                   Check services, logins, and settings files
  vapor doctor codex [--json]              Check for the Codex helper without running it
  vapor telemetry [status | enable | disable | reset]
      Official releases send usage data and crash reports after a one-time notice.
      Use `vapor telemetry disable` to turn both off. Vapor also skips them
      when DO_NOT_TRACK=1 or CI is set.
  vapor completions <bash|zsh|fish>         Print shell completion script for bash, zsh, or fish
  vapor --help | --version

ENVIRONMENT:
  VAPOR_DAEMON_URL   Local daemon URL (default: http://127.0.0.1:7845) or unix:///path/to/vapord.sock
  VAPOR_BROWSER_URL  vapor-browser URL (default: http://127.0.0.1:7846)"
    )
}
