# Forge coverage matrix

Vapor supports change requests across ten git forge families in both `vapor land` (short-lived CI watch and auto-merge) and `vapor prs` (durable babysitting, reviewer alerts, revival packets, and post-merge follow-up obligations). Run `vapor prs forges` or `vapor land --forges` (add `--json` for machine-readable output) to inspect the same table directly from the CLI.

## Coverage matrix

| Forge | Change request | Auth & CLI | `vapor prs` track & watch | `vapor prs` discovery | Revivals & follow-ups | `vapor land` checks | Failed log tail | Merge & recall | Self-hosted |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **GitHub / Enterprise** | Pull request | `gh` CLI (`GH_HOST` for Enterprise) | Full | Owner & author | Full | Full | Actions job logs | Native auto-merge + recall | Full (GHE) |
| **GitLab** | Merge request | `glab` CLI or `GITLAB_TOKEN` / `GL_TOKEN` | Full (nested subgroups) | Group & author | Full | Full (CI pipelines) | Job trace logs | Auto-merge (MWPS) + recall | Full (self-managed) |
| **Bitbucket** | Pull request | `BITBUCKET_TOKEN` or `BITBUCKET_USERNAME` + `BITBUCKET_APP_PASSWORD` | Full | Workspace & author | Full | Full (commit statuses) | Check status link | Squash merge when checks pass | Full (Data Center) |
| **Forgejo / Gitea / Codeberg** | Pull request | `FORGEJO_TOKEN` / `GITEA_TOKEN` (optional for public repos) | Full | Owner & author | Full | Full (commit statuses) | Check status link | Squash merge when checks pass | Full (any instance) |
| **Azure DevOps Repos** | Pull request | `az` CLI or `AZURE_DEVOPS_EXT_PAT` / `AZDO_PAT` | Full | Org/project & author | Full | Full (PR statuses) | Check status link | Native auto-complete + recall | Full (Azure DevOps Server) |
| **SourceHut (`sr.ht`)** | Patchset | `SRHT_TOKEN` / `SOURCEHUT_TOKEN` or `hut` CLI | Full (`lists.sr.ht` GraphQL) | List & submitter | Full | Full (`builds.sr.ht`) | Build manifest link | Patch apply via `hut` / `git am` (email workflow) | Full (custom `sr.ht`) |
| **Gerrit Code Review** | Change | `GERRIT_TOKEN` or `GERRIT_USER` + `GERRIT_PASSWORD` (optional for public) | Full (REST + XSSI guard) | Owner & project query | Full | Full (Checks API + `Verified` label) | Check run link | Submit API when checks pass | Full (GoogleSource / any host) |
| **Phabricator / Phorge** | Revision | `CONDUIT_TOKEN` / `PHABRICATOR_TOKEN` | Full (Conduit Differential) | Author & status query | Full | Full (Harbormaster builds) | Harbormaster build link | Local `arc land` (no server merge API) | Full (any instance) |
| **Tangled (ATProto)** | Pull request | `TANGLED_TOKEN` (optional for public repos) | Full (XRPC / appview) | Explicit URL / track | Full | Status inspection (`spindle`) | Pull request link | Manual / knot merge | Full (custom knot/appview) |
| **AWS CodeCommit** | Pull request | `aws` CLI (IAM / `AWS_PROFILE`) | Full (`aws codecommit`) | Repo & author | Full | PR state & approval rules | Console PR link | Squash merge via `aws` CLI | AWS commercial & GovCloud regions |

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

## Authentication

`vapord` runs with the credentials available in its environment:

- **GitHub / GHE:** Uses `gh` with your active `gh auth login` session. Self-hosted GitHub Enterprise instances pass `GH_HOST` automatically from the tracked URL's host.
- **GitLab:** Uses `GITLAB_TOKEN` or `GL_TOKEN` over HTTPS REST v4, or falls back to `glab api` when no token is set and `glab` is installed.
- **Bitbucket:** Uses `BITBUCKET_TOKEN` (Bearer) or `BITBUCKET_USERNAME` + `BITBUCKET_APP_PASSWORD` (Basic).
- **Forgejo / Gitea / Gogs / Codeberg:** Uses `FORGEJO_TOKEN` or `GITEA_TOKEN` over HTTPS REST v1. Public repositories can be inspected without a token.
- **Azure DevOps:** Uses `AZURE_DEVOPS_EXT_PAT` or `AZDO_PAT` over HTTPS REST 7.1, or falls back to `az repos pr show` when `az` is installed.
- **SourceHut (`sr.ht`):** Uses `SRHT_TOKEN` or `SOURCEHUT_TOKEN` (Bearer) against `lists.sr.ht/query` and `builds.sr.ht/query`.
- **Gerrit:** Uses `GERRIT_TOKEN` (Bearer) or `GERRIT_USER` + `GERRIT_PASSWORD` (Basic) against `/a/changes/...` (anonymous `/changes/...` works for public servers like GoogleSource).
- **Phabricator / Phorge:** Uses `CONDUIT_TOKEN` or `PHABRICATOR_TOKEN` against `/api/differential.revision.search` and `/api/harbormaster.build.search`.
- **Tangled:** Uses `TANGLED_TOKEN` (Bearer) against `/xrpc/sh.tangled.repo.pull.get` (optional for public repositories).
- **AWS CodeCommit:** Uses the installed `aws` CLI with standard IAM credentials (`AWS_PROFILE` / instance role) and derives `--region` from the console URL.

## Other forges and architectural notes

- **Compatible ecosystems:** Gogs and Codeberg share the `forgejo` adapter; Phorge shares the `phabricator` adapter; GoogleSource, AOSP, Wikimedia, Eclipse, and Qt review servers share the `gerrit` adapter; `src.ht` and `sr.ht` aliases map to `sourcehut`.
- **Non-numeric or local-only forges:** Peer-to-peer and non-numeric patch forges such as **Radicle** (40-hex OID patch identifiers over local `rad` storage) and **Fossil** (local SQLite tickets/branches) do not use numeric HTTPS change-request IDs and are not yet tracked in the numeric `tracked_prs` schema.

## Security and prompt-injection hygiene

Across every forge:

- Hostnames are strictly validated before any outbound TLS connection (no credentials in URLs, no path traversal, HTTPS only).
- Raw comment or review bodies are never interpolated into typed agent prompts or revival prompts; reviewer alerts carry only a sanitized author handle and point the session to the forge-native command or URL to read comments as untrusted data.
- Check names are sanitized before entering inbox messages or deduplication keys.
