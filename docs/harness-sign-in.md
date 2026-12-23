# Check a Claude Code sign-in before a long session

A weekly meter can show plenty of room even when the sign-in is about to expire. Check both on the machine that will run the session.

```sh
vapor harness status
```

Look for a note like `sign-in expires in 2d` next to the harness you intend to use. That number describes the stored login. A quota reset won’t extend it.

## How Vapor sees the expiry

Claude Code can give a range of dates. Its [CLI reference](https://code.claude.com/docs/en/cli-reference) describes `loginExpiresAt` as the **latest** expected end date for a stored login. Vapor uses that value when it is available. A missing date gives you no assurance about how long a sign-in will last.

Before leaving a session unattended, run `claude auth status --text` in the same Claude Code profile. If you see a range, [Anthropic recommends renewing before the earlier date](https://code.claude.com/docs/en/authentication#check-when-a-stored-login-ends). For example, if the login may end between Friday and Monday, renew before Friday for a weekend run.

On each usage pass, Vapor asks Claude Code for the sign-in status of local profiles associated with a single harness. It keeps the expiry and observation times. The [expiry reader](../crates/vapor-providers/src/claude_login.rs) uses the status response. It doesn’t need the contents of credential files.

| Time to the reported end date | What Vapor does |
| --- | --- |
| More than seven days | Omits the expiry note. |
| Seven days or less | Shows the time left in `vapor harness status` and `vapor harness ls`. |
| Three days or less | Tries automatic renewal if enabled and eligible. Otherwise it can ask you to sign in. |

## How renewal works

On a Mac running [Vapor Browser](https://vapor.town/docs/vapor-browser), you can request a renewal in advance. Check the harness ID first. This command starts a login and can authorize the sign-in in the matching browser profile.

```sh
vapor harness renew claude:work
```

Replace `claude:work` with your ID. To sign in yourself, on macOS or Linux, run this command. It starts Claude Code’s own sign-in for that login.

```sh
vapor harness login claude:work
```

Vapor confirms the sign-in after Claude Code names the account. A hold you set stays in place, even if you mentioned sign-in in the reason. To end it, run `vapor harness unhold claude:work` with your harness ID.

`vapor harness renew` works in these steps:

1. Vapor looks for Vapor Browser. For an automatic renewal it also checks that the named browser profile exists.
2. It starts `claude auth login --claudeai --email <email>` for the harness using the email Claude Code reported.
3. It opens the sign-in page in the browser profile named after the harness ID.
4. On the authorization page, Vapor checks the displayed email. When it matches, Vapor brings the window forward, clicks **Authorize** once, and hides the window. It leaves the controls for declining, switching logins, and billing alone.
5. Vapor reads Claude Code’s status again. The email and organization must match. The expiry must be more than three days away and later than the previous expiry if one was available.

An organization change deserves attention even when the email matches. Claude chooses the organization on this page. If the notification reports a different organization, run `vapor harness login` for that login and choose the intended organization before resuming work.

The sign-in address contains a one-time code. Keep it private. Vapor stores it in a restricted temporary directory and removes that directory when renewal ends. It omits the address and browser error text that could include it from notifications and command output. If the daemon shuts down during renewal, it closes the tab and hides the window.

## When Vapor cannot renew

| What you see | What to check |
| --- | --- |
| A different email in Vapor Browser | Open the browser profile named for that harness. Vapor won’t authorize the other email. |
| A sign-in screen | A manual request lets you finish the sign-in and choose **Authorize**. An automatic request closes the tab and opens a notification. |
| No authorization or no completion | Check that Vapor Browser is running and can load the page. The button can stay disabled for up to 15 seconds. Claude Code has up to ten minutes to complete the login. |
| The date didn’t advance or is within three days | Run `vapor harness login <harness-id>`. Inspect the organization as well as the email. |
| Claude asks for a verification code | Open the link in the newest email from Claude to see the code. A code from an older email is refused. |

Look for one [notification](notifications.md) of type `needs_you` with need `auth` per harness. Its key is `claude-login-expiry:<harness-id>`. **Renew sign-in** retries the login. **Dismiss** pauses automatic renewal for that expiry. An automatic attempt that fails waits six hours before retrying. A fresh reading more than three days out or removal of the harness clears the request.

## Settings

| Setting | Effect |
| --- | --- |
| `VAPOR_AUTO_RENEW_SIGN_IN=0` | Ask for attention within three days of expiry and leave renewal to you. You can use `vapor harness renew` manually. |
| `VAPOR_BROWSER_URL` | Select the Vapor Browser address. The default is `http://127.0.0.1:7846`. |
| `VAPOR_CLAUDE_BIN` | Select the `claude` executable Vapor runs. |
