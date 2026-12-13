# What Vapor can do on each Git forge

Before asking Vapor to merge a change, look at the signal your forge sends. A green result might mean that a test passed, that a reviewer approved the change, or that the forge accepted a status from another service.

```sh
vapor land --forges
vapor prs forges --json
```

Both commands read the [same table](../crates/vapor-core/src/forge.rs) without contacting a forge. Use [`vapor land --no-merge`](landing.md) inside a Vapor session to watch one change. Use [`vapor prs track`](session-messaging-and-pr-shepherd.md#pull-request-shepherding-vapor-prs) to follow a review across restarts, including a patch you sent upstream.

## Coverage matrix

These 10 forge families accept an explicit change URL. The last column describes what Vapor can request **when you authorize a merge**. Repository policy can refuse it.

| Forge | What the landing reads | What Vapor can request |
| --- | --- | --- |
| GitHub and GitHub Enterprise | Pull request checks and required check names. An Actions job can supply a log excerpt. | Auto-merge pinned to the head commit. Vapor can withdraw it or [try a direct merge](landing.md#when-the-merge-is-queued) on certain refusals. |
| GitLab | Jobs in the head pipeline, including projects in nested groups. A failed job with `allow_failure` counts as passing. | Merge when the pipeline succeeds, with the expected commit. Vapor can cancel that request. |
| Azure Repos | Pull request statuses for the organization, project, and repository | Set auto-complete or withdraw it before the merge. |
| Bitbucket | Pull request statuses on Cloud, commit build statuses on Data Center | Direct merge. Vapor reads the head again before sending the request. A push can race that request. |
| Forgejo, Gitea, and Codeberg | Combined status of the head commit | Direct merge with the expected head in `head_commit_id`. |
| Gerrit | Checks on the current revision and the Verified label | Submit the named revision. The project chooses the submit strategy. |
| AWS CodeCommit | Approval rules for the pull request revision | Direct merge with the source commit ID. Verify CI separately. |
| SourceHut | Patchset status on the mailing list. The adapter returns no build checks. | Watch only. The maintainer applies the patches locally with `hut` or `git am`. |
| Phabricator and Phorge | Harbormaster builds for a Differential revision | Watch only. The maintainer can use `arc land` locally. |
| Tangled | Spindle checks for the pull request | Watch only. The maintainer merges on the knot or in the web interface. |

**For a SourceHut patchset**, use `vapor prs track`. A landing that sees no checks for five minutes can stop while the patch is under review. For other hosts, open the job or status on the forge if the failure message has no log path.

**When using more than one forge**, check for matching paths and numbers. On one host, `team/api#84` on GitHub and `team/api!84` on GitLab can refer to the same [local watch](landing.md). Manage overlapping changes on each forge, even when you have both URLs.

**To stop a single landing in your session**, run `vapor land --cancel`. Only GitHub auto-merge, GitLab auto-merge, and Azure auto-complete have withdrawal requests. Check the forge for the outcome. A direct merge can finish before you cancel, and disabling GitHub auto-merge leaves a separate [merge queue](landing.md#limits) entry in place.

### How merge methods translate

`--method` defaults to `squash`. If you need a rebase, check the last column. A fast-forward requires the target branch to be an ancestor of your head. It cannot replay your commits onto a target that has diverged.

| Forge | `squash` | `merge` | `rebase` |
| --- | --- | --- | --- |
| GitHub | Squash | Merge commit | Rebase |
| GitLab | Enable squash | Disable squash | Disable squash |
| Azure Repos | Squash | No fast-forward | Rebase |
| Bitbucket Cloud | Squash | Merge commit | Fast-forward |
| Forgejo and Gitea | Squash | Merge | Rebase |
| AWS CodeCommit | Squash | Three-way merge | Fast-forward |

GitLab applies the project's merge method. The Bitbucket Data Center request sends `version: 0` without a strategy. Gerrit uses the project's submit rules. Bitbucket Cloud, Forgejo, and Azure requests also ask to close or delete the source branch. If you need to keep it, watch with `--no-merge` and merge on the forge yourself.

## URL and shorthand examples

Copy the HTTPS link to the change. With GitHub you can also pass a number to `vapor land` from the repository. For `vapor prs track`, quote shorthand that contains `!` or begins with `~` so the shell passes it through.

<!-- watch[land.watch] -->
```sh
vapor land --no-merge "$CHANGE_URL"
vapor prs track "$CHANGE_URL" --external
```

The following examples show the URL shapes that [Vapor parses](../crates/vapor-core/src/forge.rs). Substitute your own repository and number.

| Forge | Example |
| --- | --- |
| GitHub Enterprise | `https://git.example/team/service/pull/12` |
| GitLab | `https://gitlab.com/acme/platform/core/api/-/merge_requests/88` |
| Azure Repos | `https://dev.azure.com/contoso/webapp/_git/frontend/pullrequest/301` |
| Bitbucket Cloud | `https://bitbucket.org/myteam/backend/pull-requests/19` |
| Bitbucket Data Center | `https://bb.example/projects/ENG/repos/payments/pull-requests/7` |
| Forgejo | `https://codeberg.org/alice/crate/pulls/5` |
| Gerrit | `https://review.example/c/team/api/+/32` |
| CodeCommit | `https://us-east-1.console.aws.amazon.com/codesuite/codecommit/repositories/billing-api/pull-requests/91` |
| SourceHut | `https://lists.sr.ht/~alice/dev/patches/77` |
| Phorge | `https://reviews.example/D48210` |
| Tangled | `https://tangled.org/@alice.bsky.social/vapor/pulls/17` |

```sh
vapor prs track 'acme/api!88' --forge gitlab --host gitlab.example
vapor prs track 'alice/tool#9' --forge forgejo --host git.example
vapor prs track '~alice/dev#77' --forge sourcehut
```

To discover open changes, use `vapor prs sweep`. On GitHub, `--discover-owner` searches an owner and `--discover-author` searches an author. GitLab uses a group and an author. For Gerrit, pass the project to `--discover-owner` and the change owner to `--discover-author`. On the other seven families, register each change explicitly.

## Authentication and host scoping

Configure access for the user running `vapord` on the machine that watches the change. A login in a different terminal can work for you while the daemon lacks the environment variable or the CLI on its `PATH`.

| Forge | What the daemon uses | Host setting for a separate installation |
| --- | --- | --- |
| GitHub | `gh` signed in to the target host. Use the full URL for Enterprise. | Vapor sets `GH_HOST` for the Enterprise call. |
| GitLab | `GITLAB_TOKEN` or `GL_TOKEN`. The `glab` fallback covers GET requests only. | `GITLAB_HOST` |
| Azure Repos | `AZURE_DEVOPS_EXT_PAT` or `AZDO_PAT`. The `az repos pr show` fallback only helps `vapor prs` inspect a pull request. | `AZURE_DEVOPS_HOST` for a compatible REST 7.1 endpoint |
| Bitbucket | `BITBUCKET_TOKEN` as a bearer token. See the Cloud note below. | `BITBUCKET_HOST` |
| Forgejo | `FORGEJO_TOKEN` or `GITEA_TOKEN` | `FORGEJO_HOST` or `GITEA_HOST` |
| Gerrit | `GERRIT_TOKEN` or `GERRIT_USER` and `GERRIT_PASSWORD` | `GERRIT_HOST` |
| CodeCommit | `aws` with access to the repository. The console URL supplies the region. | AWS regional service |
| SourceHut | `SRHT_TOKEN` or `SOURCEHUT_TOKEN` for GraphQL. Applying a patch with `hut` is a separate step. | `SRHT_HOST` or `SOURCEHUT_HOST` |
| Phabricator and Phorge | `CONDUIT_TOKEN` or `PHABRICATOR_TOKEN` for Conduit | Set `PHABRICATOR_HOST` or `CONDUIT_HOST`. |
| Tangled | `TANGLED_TOKEN` for the appview | `TANGLED_HOST` |

For Bitbucket Cloud, use a [credential that supports bearer authentication](https://developer.atlassian.com/cloud/bitbucket/rest/intro/). The adapter can also send Basic credentials from `BITBUCKET_USERNAME` and `BITBUCKET_APP_PASSWORD`. That variable name predates [Atlassian's retirement of app passwords](https://support.atlassian.com/bitbucket-cloud/docs/revoke-an-app-password/).

## Other forges and architectural notes

The tracker identifies a change by a numeric ID. A Radicle patch identified by an object ID or a local Fossil branch needs a different representation. A server with a familiar URL pattern also needs compatible API endpoints. Test the read path with `--no-merge` before you rely on a self-hosted installation.

For a worked example of a commit changing between two API calls, see [How Vapor watches a change across Git forges](https://vapor.town/blog/multi-forge-pr-shepherd-and-btw-messaging).

## Security and prompt-injection hygiene

- Prefer a forge-specific host setting. `VAPOR_FORGE_HOSTS` accepts a comma-separated list and allows the named hosts across adapters. Only include hosts you trust to receive those credentials.
- The [built-in HTTPS client](../crates/vapord/src/forge_client.rs) checks DNS names and resolved addresses and connects on port 443. Adding a host for credentials does not make a private address reachable. External tools such as `gh` and `aws` use their own network configuration.
- Open reviewer comments and build logs on the forge. Treat their contents as external data. A reviewer alert identifies the author and directs the session to the discussion without typing the comment body into a prompt.

## Offline VCR cassettes

The forge adapter test suite replays JSON HTTP cassettes from [`crates/vapord/tests/fixtures/vcr/`](../crates/vapord/tests/fixtures/vcr/) across all 10 forge families without opening sockets or contacting live endpoints. The cassette helper in [`crates/vapor-test-support/src/vcr.rs`](../crates/vapor-test-support/src/vcr.rs) scrubs authorization headers, cookies, query tokens, and form or JSON credential fields before writing a cassette to disk.

```sh
cargo test -p vapord --lib forge_client::tests::vcr
VAPOR_VCR_RECORD=1 cargo test -p vapord --lib forge_client::tests::vcr
```

Run the first command for offline replay. Set `VAPOR_VCR_RECORD=1` when recording updated cassettes against live forge endpoints, and confirm that `checked_in_vcr_cassettes_contain_no_unscrubbed_secrets` passes before committing.
