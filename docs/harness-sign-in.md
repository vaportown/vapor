# Check a Claude Code sign-in before a long session

A weekly meter can show plenty of room even when the sign-in is about to expire. Check both on the machine that will run the session.

```sh
vapor harness status
```

Look for a note like `sign-in expires in 2d` next to the harness you intend to use. That number describes the stored login. A quota reset won’t extend it.

## How Vapor sees the expiry

Claude Code can give a range of dates. Its [CLI reference](https://code.claude.com/docs/en/cli-reference) describes `loginExpiresAt` as the **latest** expected end date for a stored login. Vapor starts renewal seven days before that date. If the status includes `loginExpiresAtEarliest`, Vapor starts at least a day before that earlier date. A missing date gives you no assurance about how long a sign-in will last.

Before leaving a session unattended, check the sign-in in the same Claude Code profile. If Claude Code gives a range, [Anthropic recommends renewing before the earlier date](https://code.claude.com/docs/en/authentication#check-when-a-stored-login-ends). For example, if the login may end between Friday and Monday, renew before Friday for a weekend run.

For a local profile used by just one harness, Vapor checks `claude auth status --json` when it reads usage. The [expiry reader](../crates/vapor-providers/src/claude_login.rs) takes the dates from that response.

| Time to the reported end date | What Vapor does |
| --- | --- |
| More than seven days | Omits the expiry note. |
| Seven days or less | Shows the time left in `vapor harness status` and `vapor harness ls`. |

When renewal is due, Vapor tries it automatically if enabled. To renew from **Needs you**, choose **Renew sign-in**. The time left appears beside the login. You can finish without opening a session.

## Where to enter a verification code

Enter the code in the [Claude window that requested the email](https://support.claude.com/en/articles/13189465-log-in-to-your-claude-account). Keep the code out of chat.

1. In Vapor Browser, choose **Continue with email** for the address in **Needs you**. Leave that window open.
2. Open the link in Claude’s newest email in another browser or on your phone. If you see a code, copy it.
3. In **Needs you**, choose **Enter code…** to focus Claude’s **Enter verification code** field in Vapor Browser. If you see **Open browser**, use it to find the original window.
4. Paste the code into that field and choose **Verify email address**.

If the email link replaced the form in Vapor Browser, choose **Copy code**, then **Back**. If you see **Continue with email** again, start at step one and use the new email. If you can’t go back, choose **Cancel sign-in** in **Needs you**, then **Renew sign-in**.

## How renewal works

On a Mac running [Vapor Browser](https://vapor.town/docs/vapor-browser), you can request a renewal in advance. Check the harness ID first. This command starts a login and can authorize the sign-in in the matching browser profile.

```sh
vapor harness renew claude:work
```

Replace `claude:work` with your ID. To sign in yourself, on macOS or Linux, run this command. It starts Claude Code’s own sign-in for that login.

```sh
vapor harness login claude:work
```

If an earlier release paused a login, signing in keeps that pause. Open the login in Usage and choose **Resume**, or run `vapor harness unhold claude:work` with your harness ID in your own terminal. Usage limits recover automatically.

`vapor harness renew` works in these steps:

1. Vapor looks for Vapor Browser. For an automatic renewal it also checks that the named browser profile exists.
2. It starts `claude auth login --claudeai --email <email>` for the harness using the email Claude Code reported.
3. It opens the sign-in page in the browser profile named after the harness ID.
4. On the authorization page, Vapor checks the displayed email. When it matches, Vapor can click **Authorize** once. It leaves verification, declining, switching logins, and billing to you. Keep the page open until sign-in finishes.
5. Vapor reads Claude Code’s status again. The email and organization must match. The new expiry must be later than the previous one, if known. The new sign-in must also be outside the renewal window.

If the notification reports a different organization, run `vapor harness login` for that login and choose the intended organization before resuming work.

The sign-in address contains a one-time code. Keep it private. Vapor stores it in a restricted temporary directory and removes that directory when renewal ends. It omits the address and browser error text that could include it from notifications and command output. When renewal ends, Vapor hides the window and closes the tab if it can confirm the tab belongs to that sign-in. After a service restart, choose **Renew sign-in** to start a new attempt.

## When Vapor cannot renew

| What you see | What to check |
| --- | --- |
| A different email in Vapor Browser | Open the browser profile named for that harness. Vapor won’t authorize the other email. |
| A sign-in screen | Finish signing in to the account named in **Needs you**. An automatic request closes the tab and opens a notification. |
| No authorization or no completion | Check that Vapor Browser is running and can load the page. The button can stay disabled for up to 15 seconds. Claude Code has up to ten minutes to complete the login. |
| The date didn’t advance or the new sign-in is already due for renewal | Run `vapor harness login <harness-id>`. Inspect the organization as well as the email. |
| Claude shows a code or asks for one | [Return to the verification field](#where-to-enter-a-verification-code) in the window that requested the email. |
| You cancelled or the ten minutes ran out | Choose **Renew sign-in** and request a new code. To use Claude Code’s own sign-in, choose **Use Claude Code…**. |
| Rex is missing or stopped | Run `vapor harness login <harness-id>` in a terminal. This works without a session. |

Look for one [notification](notifications.md) of type `needs_you` with need `auth` per harness. Its key is `claude-login-expiry:<harness-id>`. **Renew sign-in** starts a browser renewal. **Use Claude Code…** opens Claude Code’s own sign-in in a Rex tab. If Claude Code is waiting in that tab, either action takes you back to it. Choose **Cancel sign-in** to leave a browser renewal and try the other method.

**Dismiss** pauses automatic renewal for that expiry. An automatic attempt that fails waits six hours before retrying. Vapor clears the request when it sees a sign-in outside the renewal window or you remove the harness.

## When the service needs a proxy

If a native client works in your shell but usage checks or mission workers fail,
compare the two launches with the same login. A systemd user service, a LaunchAgent,
or a pane server can start without your shell's proxy settings.

In your own terminal, see which names Vapor has saved. The command hides the values.

```sh
vapor daemon proxy
```

On macOS and Linux, run `vapor daemon proxy --save` in the shell that works.
Vapor saves HTTP_PROXY, HTTPS_PROXY, ALL_PROXY, NO_PROXY, and their lowercase
forms in a private file at `~/.config/vapor/managed-proxy.json`. Use HTTP,
HTTPS, SOCKS5, or SOCKS5H addresses without credentials, paths, or query strings.
Choose a protocol your client supports. Keep any local bypasses in NO_PROXY.
If any setting fails validation, the previous copy stays in place.
Each save confirms the names it wrote. If two terminals change the settings,
run `vapor daemon proxy` again to see which names are in effect.

The next usage check, sign-in helper, summary, mission, or session opened from
Home can use the saved settings without a restart. A client that already
inherits a proxy keeps its own settings. If it inherits only NO_PROXY, those
exclusions take precedence. A client you start directly from a shell keeps
that shell’s settings. Existing clients and service files stay unchanged.
Run `vapor daemon proxy --clear` to remove the saved copy.

The Codex connection check and [mission conditions](missions.md) also use
these settings. HTTPS checks try HTTPS_PROXY, then ALL_PROXY. A lowercase
value takes precedence over the corresponding uppercase one. An HTTP proxy
for HTTPS traffic belongs in HTTPS_PROXY, for example
`HTTPS_PROXY=http://127.0.0.1:8123`. Check that the proxy permits HTTPS
tunnels. Run `vapor doctor` to check for unreadable settings and failed
usage checks. A login can still show an earlier reading after a failed check.
Open **Usage** and refresh the login. A successful check clears the warning.

**Ask your agent** to compare a direct check with a managed launch using a test
proxy and synthetic client. Keep real addresses and credentials out of the test.

## Settings

To handle every renewal yourself, turn off [Renew sign-ins](settings.md) with `vapor settings renew-sign-ins off`. You’ll still see expiry warnings. The following variables apply to the service.

| Setting | Effect |
| --- | --- |
| `VAPOR_AUTO_RENEW_SIGN_IN=0` | Ask you to sign in when renewal is due. You can use `vapor harness renew` manually. |
| `VAPOR_BROWSER_URL` | Select the Vapor Browser address. The default is `http://127.0.0.1:7846`. |
| `VAPOR_CLAUDE_BIN` | Select the `claude` executable Vapor runs. |
