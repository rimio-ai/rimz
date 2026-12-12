# Gitea CLI (`gt`) upstream reference

> RimZ's Gitea mapping lives in [state.md](../../internals/sidebar/state.md#pr-state) for sidebar PR and CI reads, and [worktrees.md](../../internals/harness/worktrees.md#from-a-pull-request) for `--from-pr` head resolution. This page describes upstream `gt` and makes no claim about what RimZ supports.

This page records the upstream surface of Gitea's official CLI (`gt`) that a forge integration depends on: repository and instance selection, `gt pr list` JSON output, `gt api` raw REST passthrough, exit codes and structured errors, non-interactive flags, and environment configuration.

## Baseline and sources

Baseline: **gt 2.1.0**, tag [`v2.1.0`](https://gitea.com/gitea/cli/releases/tag/v2.1.0) (published 2026-11-30), checked 2026-12-10 against the installed Linux x64 binary (`gt --version` prints `gt version 2.1.0 (2026-11-30)`) and source at `gitea.com/gitea/cli` tag `v2.1.0`. Live Forgejo and Codeberg instances were not probed against this baseline; `gt` 2.1.0 source includes Forgejo-aware version parsing in [`comparableVersion`](https://gitea.com/gitea/cli/src/tag/v2.1.0/internal/app/gitea_version.go).

| Surface | Source |
| --- | --- |
| Release baseline | <https://gitea.com/gitea/cli/releases/tag/v2.1.0> |
| Global flags, repo/instance resolution, env, JSON errors | `gt help environment` (2.1.0) |
| JSON, CSV, template formatting, compatibility promise | `gt help formatting` (2.1.0) |
| Exit code table | `gt help exit-codes` (2.1.0) |
| Pull request list flags and JSON fields | `gt pr list --help`, `gt schema pr list` (2.1.0), [`internal/services/pulls.go`](https://gitea.com/gitea/cli/src/tag/v2.1.0/internal/services/pulls.go) (`pullFrom`), [`internal/services/helpers.go`](https://gitea.com/gitea/cli/src/tag/v2.1.0/internal/services/helpers.go) (`listEvery`, `filteredPage`) |
| Raw API passthrough | `gt api --help` (2.1.0) |
| Settings files and update notifier | `gt config --help`, `gt upgrade --help` (2.1.0), [`internal/app/upgrade.go`](https://gitea.com/gitea/cli/src/tag/v2.1.0/internal/app/upgrade.go) (`notifiesUpdates`) |
| Unauthenticated and credential-URL exit codes | Isolated 2.1.0 probes with empty `GITEA_CLI_CONFIG_DIR` and `GITEA_CLI_ERROR_FORMAT=json` |
| Structured JSON error lines (HTTP 404, 500, connection refused, `http_timeout`) | Isolated 2.1.0 probes against a loopback HTTP server with empty `GITEA_CLI_CONFIG_DIR`, dummy `GITEA_TOKEN`, and `GITEA_CLI_ERROR_FORMAT=json` |

## Instance and repository selection

Global flags work before or after the subcommand on built-in commands (`gt help environment`). For repository-scoped commands, `gt` resolves the target repository in this order:

1. `-R` / `--repo <OWNER/REPO|URL>`
2. `GITEA_CLI_REPO`
3. `--remote <name>`
4. `git config gt.repository` (set by `gt repo set-default`)
5. Git remote discovery in `--cwd` (or the current directory): configured `remote` preference, the base remote recorded by `gt pr checkout`, the current branch's remote, `upstream`, then `origin`, skipping remotes without an account or outside `--host` / `GITEA_TOKEN`. Like `gh`, a clone with both `upstream` and `origin` prefers `upstream` over `origin`.

`gt` resolves the Gitea instance in this order (`gt help environment`):

1. The URL given in `-R` / `--repo` (or `GITEA_CLI_REPO`)
2. `--host <URL>` (takes the web instance URL, including any base path, not an SSH host)
3. `GITEA_CLI_HOST` or `GITEA_INSTANCE_URL`
4. `default_host` in `config.yml`
5. The sole instance with a configured account, or the instance of the clone's discovered remote

Three resolution rules affect non-interactive callers (verified on 2.1.0):

- **A bare slug (`-R owner/repo`) carries no instance URL.** Without `--host`, `gt` selects `default_host` rather than the working directory's `origin` host, or exits 4 (`no instance selected`) when no default or sole instance exists.
- **`gt api <endpoint>` falls back to `default_host` without `-R <URL>`.** Passing `--remote origin` or running inside a checkout on another host does not prevent `gt api` from querying `default_host`. Passing `-R <origin URL>` pins `gt api` to that instance, fails when no account or SSH mapping matches it, and resolves `{owner}` and `{repo}` placeholders in the endpoint path.
- **Full repository URLs in `-R <URL>` pin both instance and repository.** HTTPS URLs match the instance URL in `hosts.yml`; SSH URLs (`ssh://git@host:port/owner/repo.git` and scp-style `git@host:owner/repo.git`) match the instance's configured `ssh_host` in `hosts.yml` (or `GITEA_INSTANCE_SSH_HOST` with `GITEA_TOKEN`), working from any working directory and outranking `GITEA_CLI_REPO`.

### Credential-URL refusal

`gt` rejects any HTTP or HTTPS repository URL in `-R` that carries userinfo, including `https://user:secret@host/org/repo.git`, `https://user@host/org/repo.git`, and an empty `https://@host/org/repo.git` (2.1.0 probe). All three fail before authentication lookup with exit code 2 (`usage`) and:

```json
{"error":{"code":2,"kind":"usage","message":"repository URLs must not embed credentials"}}
```

SSH forms (`ssh://git@host:22/org/repo.git` and `git@host:org/repo.git`) pass URL validation and proceed to `ssh_host` lookup. An `ssh://` URL with a password (`ssh://git:secret@host:22/org/repo.git`) fails with the same message, and the `git+ssh://` and `ssh+git://` schemes that git accepts fail with `invalid repository URL`, each with exit code 2 (2.1.0 probe).

## Non-interactive execution and update notifier

- `--no-input` disables interactive prompts and implicit editor or browser launches (`gt help environment`).
- When stdout is piped or redirected, `gt` disables color and prints compact single-line JSON; indentation and color apply only on a terminal (`gt help environment`, `gt help formatting`).
- After a command, `gt` checks `gitea.com` for newer releases at most once per day, only when not in CI and both stdout and stderr are TTYs (`gt upgrade --help`, `internal/app/upgrade.go` `notifiesUpdates`). Piped subprocesses trigger no release check. Setting `GITEA_CLI_NO_UPDATE_NOTIFIER` or `gt config set update_notifier disabled` disables the check unconditionally.

## Pull request listing (`gt pr list`)

```sh
gt pr list --state <open|closed|merged|all> --limit <1..1000> --json <fields> -R <url> --no-input
```

- `--state` defaults to `open` and accepts `open`, `closed`, `merged`, or `all`.
- `-L` / `--limit` accepts `1..1000` (default `30`) and fetches multiple server pages automatically (`listEvery` / `filteredPage` in `internal/services/helpers.go`) rather than stopping at Gitea's per-page cap.
- Results are returned newest first (overridable with `--sort`), as a JSON array (`[]` when empty).
- Text output and JSON key order are not stable across releases; `--json` and `--jq` field names and JSON types are stable under `gt`'s compatibility promise (fields are only added, deprecations last at least one release, and absent values serialize as `null`, per `gt help formatting`).

### Selected JSON fields (`gt schema pr list`, 2.1.0)

| Field | Type | Nullable | Notes |
| --- | --- | --- | --- |
| `number` | integer | no | Pull request index. |
| `state` | string | no | `"open"`, `"closed"`, or `"merged"`. `gt` sets `"merged"` when Gitea's `HasMerged` is true. |
| `head` | string | no | Always the bare head branch name, never `owner:branch`. Built from `head.Ref`, or `head.Label` with `owner:` stripped when the branch was deleted (`pullFrom` in `internal/services/pulls.go`). |
| `head_repo` | string | no | Source repository slug as `"owner/repo"`, or `""` when the fork repository has been deleted. Cross-repository pull requests differ from the target repository slug or are empty. |
| `head_remote_deleted` | boolean | no | Whether the head branch's remote repository was deleted. |
| `head_sha` | string | no | Head commit SHA. |
| `base` | string | no | Base branch name. |
| `created_at` | string (`date-time`) | yes | RFC 3339 UTC timestamp. |
| `merged` | boolean | no | Whether the pull request was merged. |
| `merged_at` | string (`date-time`) | yes | RFC 3339 UTC merge timestamp. |
| `merge_commit_sha` | string | yes | Merge commit SHA. |
| `draft` | boolean | no | Draft flag. |
| `mergeable` | boolean | no | Mergeability flag. |
| `url` | string | no | Web URL of the pull request. |

Additional schema fields in 2.1.0 are `assignees`, `author`, `body`, `comments`, `due_date`, `id`, `labels`, `locked`, `milestone`, `pinned`, `title`, and `updated_at`. Five fields trigger extra per-PR API requests when requested in `--json`, `--csv`, `--jq`, or `--template`: `reviewers`, `reviewer_teams`, `reviews`, `review_decision`, and `merged_by` (`gt pr list --help`).

Observed single-line piped output shape for `--json number,state,head,head_repo,base,created_at` (2.1.0 capture, sanitized to `org/repo`):

```json
[{"base":"main","created_at":"2026-09-25T07:58:38Z","head":"branch-0","head_repo":"org/repo","number":10,"state":"merged"}]
```

## Raw API passthrough (`gt api`)

```sh
gt api <endpoint> -R <url> --no-input
```

- `<endpoint>` is a path under `/api/v1` (such as `repos/org/repo/pulls/1` or `repos/org/repo/commits/feature/status`) or a full API URL on the selected instance. `{owner}`, `{repo}`, and `{branch}` placeholders resolve from `-R` or the checkout (`gt api --help`).
- Default HTTP method is `GET` (switches to `POST` when `-f`, `-F`, or `--input` supplies a body).
- On 2xx responses, `gt api` prints the raw Gitea REST API response body to stdout (compact single-line JSON when piped).
- On non-2xx responses, `gt api` prints the response body to stdout and an error naming the failure to stderr. Against a loopback server with `GITEA_TOKEN` set (2.1.0), a 401 exits 4, and a 403 (also one whose body names a missing token scope), a 404, and a 500 exit 1.

Two Gitea REST API endpoints have quirks in their raw payloads (observed through `gt api` 2.1.0):

- **`GET repos/<owner>/<repo>/pulls/<n>`**: returns Gitea's raw pull request object. Unlike `gt pr list`, raw `state` is `"closed"` on merged pull requests (`merged: true`, `merged_at` populated with server timezone offset, `merge_commit_sha` populated). `head` is an object `{label, ref, sha, repo_id, repo}` where `head.ref` may carry `refs/pull/<n>/head` instead of the branch name and `head.repo` is `null` when a fork repository was deleted.
- **`GET repos/<owner>/<repo>/commits/<ref>/status`**: returns Gitea's combined commit status object with keys `state`, `sha`, `total_count`, `statuses`, `repository`, `commit_url`, and `url`. For a commit with no reported statuses, Gitea returns `state: "pending"`, `total_count: 0`, and `statuses: null` (or `[]`). Gitea's `CommitStatusState` includes `"pending"`, `"success"`, `"error"`, `"failure"`, and `"warning"`. For a commit SHA or ref the repository does not have, Gitea answers HTTP 404 (`go-gitea/gitea@v1.27.3:routers/api/v1/repo/status.go::GetCombinedCommitStatusByRef`).

## Exit codes and structured errors

Exit codes from `gt help exit-codes` (2.1.0):

| Code | JSON `kind` | Meaning |
| --- | --- | --- |
| `0` | none | Success, including an empty list. |
| `1` | `failure` | Command or API failure (including non-2xx HTTP responses and `http_timeout` expiry). |
| `2` | `usage` | Usage error: unknown command or flag, missing or invalid argument, embedded credentials in `-R`, `GITEA_TOKEN` without `GITEA_CLI_HOST`/`GITEA_INSTANCE_URL`, or an SSH `-R` / remote host not mapped to any configured instance's `ssh_host`. |
| `3` | `canceled` | Declined confirmation, canceled prompt, wait `--timeout` expiry, or timed-out browser auth. |
| `4` | `authentication` | Authentication missing or rejected, no account for the selected HTTPS instance, no instance selected, or token lacks a required scope. |
| `5` | `unsuccessful` | `gt run watch` or `gt workflow run --follow` completed without success. |
| `6` | `head_mismatch` | `gt run watch --expect-head` or `gt pr merge --match-head-commit` mismatch. |
| `8` | `pending` | `gt pr checks` still has pending checks. |
| `130` | none | Interrupted with Ctrl-C. |

With `GITEA_CLI_ERROR_FORMAT=json`, failures emit one JSON line on stderr (`{"error":{"code":N,"kind":"...","message":"...","status":HTTP?}}`) while keeping stdout and the exit codes above identical to default text errors (`gt help environment`; verified on 2.1.0 against a loopback HTTP server with empty `GITEA_CLI_CONFIG_DIR` and dummy `GITEA_TOKEN`). `error.status` is a JSON integer present only when the server returned an HTTP status (such as `404`, `500`, `401`, or `403`) and omitted on connection failures and `http_timeout` expiry (2.1.0 loopback probes, stderr lines):

```json
{"error":{"code":1,"kind":"failure","message":"not found (HTTP 404 GET /api/v1/repos/org/repo/commits/missing/status): GetCommit: object does not exist [id: missing, rel_path: ]","status":404}}
{"error":{"code":1,"kind":"failure","message":"Gitea API returned HTTP 500 for GET /api/v1/repos/org/repo/commits/err500/status: internal server error","status":500}}
{"error":{"code":1,"kind":"failure","message":"cannot reach http://127.0.0.1:58217 (connection refused); check --host or your network"}}
{"error":{"code":1,"kind":"failure","message":"http://127.0.0.1:40867 did not respond within http_timeout (100ms); raise GITEA_CLI_HTTP_TIMEOUT"}}
```

The variable and the numeric `error.status` field ship from `gt` 1.1.0 ([`internal/app/error_json.go`](https://gitea.com/gitea/cli/src/tag/v1.1.0/internal/app/error_json.go) at tag `v1.1.0`, read at the source); tags `v0.1.0`, `v0.2.0`, and `v1.0.0` have neither and print plain `Error: ...` text, so RimZ reads every failure from those releases, a 404 included, as an error.

Note the split between HTTPS and SSH when an instance is not configured (2.1.0 probes with empty `GITEA_CLI_CONFIG_DIR`):

- `gt pr list ... -R https://gitea.example.test/org/repo.git --no-input` and `gt api ... -R https://gitea.example.test/org/repo.git --no-input` exit **4** (`kind: "authentication"`, `no account for https://gitea.example.test (instance from --repo)`).
- `gt pr list ... -R git@gitea.example.test:org/repo.git --no-input`, `gt pr list ... -R ssh://git@gitea.example.test:22/org/repo.git --no-input`, and the corresponding `gt api` calls exit **2** (`kind: "usage"`, `SSH remote does not match a configured instance`). Both `usage` errors and unknown flags share exit code 2 and `kind: "usage"`.

## Configuration and environment

Preferences live in `config.yml` and per-instance accounts and SSH host mappings live in `hosts.yml`, inside `$GITEA_CLI_CONFIG_DIR` (default `gitea-cli` under the XDG config directory; `gt config path` prints both paths). Key environment variables (`gt help environment`):

| Variable | Effect |
| --- | --- |
| `GITEA_CLI_CONFIG_DIR` | Configuration directory holding `config.yml` and `hosts.yml`. |
| `GITEA_CLI_HOST`, `GITEA_INSTANCE_URL` | Instance web URL overriding `default_host`. |
| `GITEA_TOKEN` | Access token used instead of stored credentials. |
| `GITEA_INSTANCE_SSH_HOST` | SSH host identifying the `GITEA_TOKEN` instance's remotes. |
| `GITEA_CLI_USER` | Account name on the selected instance. |
| `GITEA_CLI_REPO` | Repository as `OWNER/REPO` or URL (outranked by `-R`). |
| `GITEA_CLI_HTTP_TIMEOUT` | HTTP timeout overriding `config.yml`. |
| `GITEA_CLI_ERROR_FORMAT` | Error output format on stderr: `text` or `json`. |
| `GITEA_CLI_NO_UPDATE_NOTIFIER` | Disables the daily release check when set. |
