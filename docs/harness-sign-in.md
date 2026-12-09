# Claude Code sign-in renewal

A Claude Code sign-in lasts about 28 days. Vapor reads when each Claude harness's sign-in expires and renews it in Vapor Browser before it runs out, so a session never stops on an expired login. When Vapor cannot renew it, a notification tells you what to do.

```console
$ vapor harness status
  Work · weekly meter · 6.0–9.5h at recent pace · sign-in expires in 2d
$ vapor harness renew claude:work
Renewing the Claude Code sign-in for `claude:work` in Vapor Browser...
Renewed `claude:work`. Sign-in expires in 27d.
```

## How Vapor sees the expiry

Each usage pass runs `claude auth status --json` for every Claude profile on this machine that one harness uses, and reads `loginExpiresAt`. `vapor harness status` and `vapor harness ls` show "sign-in expires in 2d" when the expiry is less than 7 days away. Vapor keeps only the expiry and when it read it; it never reads tokens, the keychain, or credential files.

## How renewal works

Within 3 days of expiry, Vapor renews the sign-in on its own. `vapor harness renew <harness-id>` does the same at any time.

1. Vapor runs `claude auth login --claudeai --email <email>` for the harness's profile, with the email `claude auth status` reports.
2. Claude Code hands its sign-in page to Vapor instead of your default browser. Vapor opens it in the harness's Vapor Browser profile, the profile named after the harness id, such as `claude:work`.
3. When the page shows "Logged in as" with the harness's own email, Vapor brings the window to the front, clicks Authorize once, and hides the window again.
4. Claude Code finishes the sign-in. Vapor reads the status again and counts the renewal only when the email and organization match and the expiry moved later.

Vapor never clicks Decline, the button that switches to another login, or anything about plans or billing. While a renewal is pending, and after one is stopped, the old sign-in stays valid.

The sign-in page carries a one-time code. Vapor keeps its address in a file only you can read, in a private folder it removes when the renewal ends, and never writes it to a log.

## When Vapor cannot renew

Vapor stops and opens a notification when:

- The Vapor Browser profile is signed in to Claude with a different email. Vapor does not click anything.
- The profile is not signed in to Claude. When you asked for the renewal, Vapor shows the window with "Sign in to Claude as <email>, then click Authorize." An automatic renewal opens nothing for a profile Vapor Browser does not have.
- Authorize stays disabled for 15 seconds, the page does not load, or Claude Code does not finish within 10 minutes.

The notification is one `needs_you` record with need `auth` and the key `claude-login-expiry:<harness-id>`. It says why the renewal failed and offers two actions: Renew sign-in starts another renewal now, and Dismiss quiets the record until the expiry changes. After a failure, automatic renewal waits 6 hours before it tries that harness again. The record resolves as `cleared` once the expiry is more than 3 days away, whether Vapor renewed the sign-in or you ran `/login` in Claude Code, and when you remove the harness.

## Settings

| Setting | Effect |
| --- | --- |
| `VAPOR_AUTO_RENEW_SIGN_IN=0` | Turns automatic renewal off. Vapor opens the notification within 3 days of expiry instead, and `vapor harness renew` still works. |
| `VAPOR_BROWSER_URL` | The Vapor Browser address, `http://127.0.0.1:7846` by default. |
| `VAPOR_CLAUDE_BIN` | The `claude` program Vapor runs. |
