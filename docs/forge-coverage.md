# Forge coverage matrix

Vapor supports change requests across ten git forge families in both `vapor land` (short-lived CI watch and auto-merge) and `vapor prs` (durable babysitting, reviewer alerts, revival packets, and post-merge follow-up obligations). Run `vapor prs forges` or `vapor land --forges` (add `--json` for machine-readable output) to inspect the same table directly from the CLI.

## Coverage matrix

| Forge | Change request | Auth & CLI | `vapor prs` track & watch | `vapor prs` discovery | Revivals & follow-ups | `vapor land` checks | Failed log tail | Merge & recall | Self-hosted |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **GitHub / Enterprise** | Pull request | `gh` CLI (`GH_HOST` for Enterprise) | Full | Owner & author | Full | Full | Actions job logs | Native auto-merge + recall | Full (GHE) |
| **GitLab** | Merge request | `glab` CLI or `GITLAB_TOKEN` / `GL_TOKEN` | Full (nested subgroups) | Group & author | Full | Full (CI pipelines) | Job trace link | Auto-merge (MWPS) + recall | Full (self-managed) |
| **Bitbucket** | Pull request | `BITBUCKET_TOKEN` or `BITBUCKET_USERNAME` + `BITBUCKET_APP_PASSWORD` | Full (Cloud REST 2.0 + DC REST 1.0) | Explicit URL / track | Full | Full (commit statuses) | Check status link | Squash merge when checks pass | Full (Data Center) |
| **Forgejo / Gitea / Codeberg** | Pull request | `FORGEJO_TOKEN` / `GITEA_TOKEN` (optional for public repos) | Full | Explicit URL / track | Full | Full (commit statuses) | Check status link | Squash merge when checks pass | Full (any instance) |
| **Azure DevOps Repos** | Pull request | `az` CLI or `AZURE_DEVOPS_EXT_PAT` / `AZDO_PAT` | Full | Explicit URL / track | Full | Full (PR statuses) | Check status link | Native auto-complete + recall | Full (Azure DevOps Server) |
| **SourceHut (`sr.ht`)** | Patchset | `SRHT_TOKEN` / `SOURCEHUT_TOKEN` or `hut` CLI | Full (`lists.sr.ht` GraphQL) | Explicit URL / track | Full | Watch patchset status (`--no-merge`) | Patchset URL link | Patch apply via `hut` / `git am` (email workflow) | Full (custom `sr.ht`) |
| **Gerrit Code Review** | Change | `GERRIT_TOKEN` or `GERRIT_USER` + `GERRIT_PASSWORD` (optional for public) | Full (REST + XSSI guard) | Owner & project query | Full | Full (Checks API + `Verified` label) | Check run link | Revision-pinned Submit API | Full (GoogleSource / any host) |
| **Phabricator / Phorge** | Revision | `CONDUIT_TOKEN` / `PHABRICATOR_TOKEN` | Full (Conduit Differential) | Explicit URL / track | Full | Full (Harbormaster buildables) | Harbormaster build link | Local `arc land` (no server merge API) | Full (any instance) |
| **Tangled (ATProto)** | Pull request | `TANGLED_TOKEN` (optional for public repos) | Full (XRPC / appview) | Explicit URL / track | Full | Spindle checks (watch-only) | Pull request link | Manual / knot merge | Full (custom knot/appview) |
| **AWS CodeCommit** | Pull request | `aws` CLI (IAM / `AWS_PROFILE`) | Full (`aws codecommit`) | Explicit URL / track | Full | Approval rule evaluation | Console PR link | Squash merge via `aws` CLI | AWS commercial & GovCloud regions |

## URL and shorthand examples

Pass any HTTPS change-request URL directly to `vapor land` or `vapor prs track`:

```console
# GitHub & GitHub Enterprise
$ vapor prs track https://github.com/vaportown/vapor/pull/295
$ vapor prs track https://git.corp.example/team/service/pull/12

# GitLab (including nested subgroups and self-managed instances)
$ vapor prs track https://gitlab.com/acme/platform/core/api/-/merge_requests/88
$ vapor land https://gitlab.corp.example/acme/api/-/merge_requests/14 --no-merge

# Bitbucket Cloud & Data Center
$ vapor prs track https://bitbucket.org/myteam/backend/pull-requests/19
$ vapor prs track https://bb.corp.example/projects/ENG/repos/payments/pull-requests/7

# Forgejo, Gitea, Gogs, and Codeberg
$ vapor prs track https://codeberg.org/alice/crate/pulls/5
$ vapor prs track alice/tool#9 --forge forgejo --host git.selfhosted.example

# Azure DevOps Repos
$ vapor prs track https://dev.azure.com/contoso/webapp/_git/frontend/pullrequest/301

# SourceHut (lists.sr.ht / src.ht)
$ vapor prs track https://lists.sr.ht/~sircmpwn/sr.ht-dev/patches/54321
$ vapor prs track ~alice/dev#77 --forge sr.ht

# Gerrit Code Review (GoogleSource, AOSP, Wikimedia, Qt, self-hosted)
$ vapor prs track https://go-review.googlesource.com/c/go/+/612345

# Phabricator / Phorge Differential
$ vapor prs track https://reviews.freebsd.org/D48210

# Tangled (ATProto git forge)
$ vapor prs track https://tangled.org/@alice.bsky.social/vapor/pulls/17

# AWS CodeCommit
$ vapor prs track https://us-east-1.console.aws.amazon.com/codesuite/codecommit/repositories/billing-api/pull-requests/91
```

## Authentication and host scoping

`vapord` runs with the credentials available in its environment. To prevent ambient tokens from ever leaking to untrusted URL hosts, ambient environment tokens are sent **only** to each forge's default host or to self-hosted hostnames explicitly allowlisted via `VAPOR_FORGE_HOSTS` (comma-separated) or the forge-specific `*_HOST` environment variable:

- **GitHub / GHE:** Uses `gh` with your active `gh auth login` session. Self-hosted GitHub Enterprise instances pass `GH_HOST` automatically from the tracked URL's host.
- **GitLab:** Uses `GITLAB_TOKEN` or `GL_TOKEN` over HTTPS REST v4 (scoped to `gitlab.com`, `GITLAB_HOST`, or `VAPOR_FORGE_HOSTS`), or falls back to `glab api` when no token is set and `glab` is installed.
- **Bitbucket:** Uses `BITBUCKET_TOKEN` (Bearer) or `BITBUCKET_USERNAME` + `BITBUCKET_APP_PASSWORD` (Basic), scoped to `bitbucket.org`, `BITBUCKET_HOST`, or `VAPOR_FORGE_HOSTS`. Uses Cloud REST 2.0 on `bitbucket.org` and Data Center REST 1.0 on self-hosted instances.
- **Forgejo / Gitea / Gogs / Codeberg:** Uses `FORGEJO_TOKEN` or `GITEA_TOKEN` over HTTPS REST v1 (scoped to `codeberg.org`, `FORGEJO_HOST` / `GITEA_HOST`, or `VAPOR_FORGE_HOSTS`). Public repositories can be inspected without a token.
- **Azure DevOps:** Uses `AZURE_DEVOPS_EXT_PAT` or `AZDO_PAT` over HTTPS REST 7.1 (scoped to `dev.azure.com`, `AZURE_DEVOPS_HOST`, or `VAPOR_FORGE_HOSTS`), or falls back to `az repos pr show` when `az` is installed.
- **SourceHut (`sr.ht`):** Uses `SRHT_TOKEN` or `SOURCEHUT_TOKEN` (Bearer) against `lists.sr.ht/query` (scoped to `lists.sr.ht`, `SRHT_HOST`, or `VAPOR_FORGE_HOSTS`).
- **Gerrit:** Uses `GERRIT_TOKEN` (Bearer) or `GERRIT_USER` + `GERRIT_PASSWORD` (Basic) against `/a/changes/...` (scoped to `*.googlesource.com`, `GERRIT_HOST`, or `VAPOR_FORGE_HOSTS`; anonymous `/changes/...` works for public servers).
- **Phabricator / Phorge:** Uses `CONDUIT_TOKEN` or `PHABRICATOR_TOKEN` against `/api/differential.revision.search`, `/api/harbormaster.buildable.search`, and `/api/harbormaster.build.search` (scoped to `PHABRICATOR_HOST`, `CONDUIT_HOST`, or `VAPOR_FORGE_HOSTS`).
- **Tangled:** Uses `TANGLED_TOKEN` (Bearer) against `/xrpc/sh.tangled.repo.pull.get` (scoped to `tangled.org`, `tangled.sh`, `TANGLED_HOST`, or `VAPOR_FORGE_HOSTS`; optional for public repositories).
- **AWS CodeCommit:** Uses the installed `aws` CLI with standard IAM credentials (`AWS_PROFILE` / instance role) and derives `--region` from the console URL.

## Other forges and architectural notes

- **Compatible ecosystems:** Gogs and Codeberg share the `forgejo` adapter; Phorge shares the `phabricator` adapter; GoogleSource, AOSP, Wikimedia, Eclipse, and Qt review servers share the `gerrit` adapter; `src.ht` and `sr.ht` aliases map to `sourcehut`.
- **Non-numeric or local-only forges:** Peer-to-peer and non-numeric patch forges such as **Radicle** (40-hex OID patch identifiers over local `rad` storage) and **Fossil** (local SQLite tickets/branches) do not use numeric HTTPS change-request IDs and are not yet tracked in the numeric `tracked_prs` schema.

## Security and prompt-injection hygiene

Across every forge:

- Hostnames are strictly validated (DNS names only, port 443 only, no IP literals or `localhost`/`.local`/`.internal`), and resolved IP addresses are verified to be globally routable before any outbound TCP/TLS connection.
- Ambient environment tokens are never sent to arbitrary URL hosts outside each forge's default host or explicit `VAPOR_FORGE_HOSTS` / `*_HOST` allowlist.
- Raw comment or review bodies are never interpolated into typed agent prompts or revival prompts; reviewer alerts carry only a sanitized author handle and point the session to the forge-native command or URL to read comments as untrusted data.
- Commit references and check names are sanitized before entering URL paths, inbox messages, or deduplication keys.
