# MCP guide

This page documents graft's MCP server, which exposes bounded source-control
reads and writes to agents, and lists every tool with its arguments, results and
errors.

Prerequisites: the `graft` CLI and a token for a graft server (see the
[server guide](server.md#tokens-and-scopes)).

Every result is capped at 64 KiB. List and patch tools may return less than the
requested limit to stay under that cap.

## Register the server

From a graft working copy, print the registration for your agent client:

```sh
graft mcp --print-config claude
graft mcp --print-config codex
graft mcp --print-config cursor
```

The generated registration starts `graft mcp` over stdio. It never prints a
token. The token is read from Graft's configured server, a configured token
file, or `GRAFT_TOKEN`; it is never a tool argument.

An agent without a checkout can connect by streamable HTTP to the Graft
server's `/mcp` endpoint. Configure that URL and its bearer token in the MCP
client rather than passing a token to any tool. HTTP provides repository and
workspace operations, while working-copy-only behavior is available only from
`graft mcp` over stdio inside a working copy.

## Results, paging, and errors

- Results are structured JSON. Tool arguments reject unknown fields.
- When a result has `next`, call the same tool again with that value as
  `cursor`. Continue until `next` is `null`; a short page is not the last page.
- `graft_read` uses `next_offset`: pass it back as `offset` until it is `null`.
- Patches are capped. Each text patch is at most 4 KiB and reports
  `truncated: true` when clipped; binary changes have a null patch.
- Errors are structured and include `kind` and `message`. API errors also
  report `retryable`. Common kinds include `invalid_argument`, `not_found`,
  `unauthenticated`, `permission_denied`, `stale_base`, `conflict`, `contended`,
  `unavailable`, and `needs_working_copy`. A `conflict` result identifies the
  target and paths to resolve; `stale_base` means the line moved and the
  workspace must be synchronized before retrying.

## Read tools

### `graft_log`

Reads first-parent history, optionally restricted to paths.

- Arguments: `repo` and `from` are required; `until`, `paths`, `limit` (1-100,
  default 50), and `cursor` are optional.
- Result: `changesets` contains bounded changeset summaries and `next` is the
  resume token. Keep paging with `cursor` while `next` is set.
- Errors: invalid refs or paths use `invalid_argument` or `not_found`.

### `graft_show`

Reads one changeset and its first-parent patch.

- Arguments: required `repo` and `changeset`; optional `limit` (1-100, default
  20) and `cursor`.
- Result: `changeset`, `files`, and `next`. File entries include `path`, `op`,
  `kind`/`id` for puts, `patch`, and `truncated`. Keep paging with `cursor`.
- Errors: an unknown changeset is `not_found`.

### `graft_diff`

Diffs two snapshots, optionally for selected paths.

- Arguments: required `repo`, `from`, and `to`; optional `paths`, `patch`
  (default true), `limit` (1-100, default 20), and `cursor`.
- Result: `files` and `next`; file entries use the same capped patch shape as
  `graft_show`. Keep paging with `cursor`.
- Errors: invalid snapshots or paths are typed errors.

### `graft_blame`

Reads line origins for a bounded window of one file.

- Arguments: required `repo`, `at`, and `path`; optional zero-based
  `start_line` and exclusive `end_line` (at most 1,000 lines by default).
- Result: file identity and a `lines` array with line ranges and originating
  changesets. Request another range to continue.
- Errors: missing or non-text files return a typed error.

### `graft_read`

Reads a bounded byte range from one file.

- Arguments: required `repo`, `at`, and `path`; optional `offset` (default 0)
  and `limit` (1-65,536 bytes, default 16,384).
- Result: `path`, `kind`, `encoding`, `data`, `offset`, and `next_offset`.
  Continue by passing `next_offset` as `offset` until it is null.
- Errors: missing paths, invalid offsets, and directories are typed errors.

### `graft_search`

Searches file contents at one snapshot without a clone or workspace. Needs
only `repo:<r>:read`.

- Arguments: required `repo` and `pattern`; optional `at` (an id or ref,
  default `main`), `regex` (Rust regex syntax; default a literal),
  `ignore_case`, `paths` (prefixes), `globs` (`*.rs`; a glob holding `/`
  matches the full path), `context` (0-10 lines), `limit` (1-200 matches,
  default 50), and `cursor`.
- Result: `matches` (each `path`, 1-based `line`, `text`, `before`, `after`;
  lines are capped at 512 bytes), `next`, `truncated`, `files_scanned` and
  `files_skipped` (binary or over 1 MiB). Each call reads at most 20,000
  files and 64 MiB; `truncated: true` means it stopped on that budget, and
  `next` resumes it. Keep paging with `cursor` while `next` is set.
- Errors: an empty or invalid pattern, glob or cursor is `invalid_change`.
  The same search is `GET /v1/repos/<r>/search` on the server and
  `g grep` on the command line.

### `graft_ls`

Lists a directory at a snapshot.

- Arguments: required `repo` and `at`; optional `path` (root by default),
  `recursive` (default false), `limit` (1-500, default 100), and `cursor`.
- Result: `entries` with path, kind, and object id, plus `next`. Keep paging
  with `cursor`.
- Errors: a missing directory or invalid path is typed.

### `graft_status`

Reads the current working copy's repository, workspace, and changed paths.

- Arguments: required `repo`.
- Result: working-copy repository/workspace identity and a capped changed-file
  summary.
- Errors: `needs_working_copy` outside stdio `graft mcp`, or when the requested
  repository is not the current working copy.

### `graft_upstream`

Shows how far a workspace is behind its line and predicts whether its work
merges cleanly onto the tip.

- Arguments: required `repo`; optional `workspace` (defaults to the current
  working copy), `limit` (1-100, default 50), and `cursor`.
- Result: `line`, `workspace`, `base`, `head`, `tip`, `up_to_date`, `behind`,
  `changed`, `overlaps`, `stack_conflict`, `clean`, and `next`. Keep paging the
  `changed` list with `cursor`.
- Errors: `workspace` is required outside a working copy; missing workspaces
  and refs are typed errors.

### `graft_draft_overlap`

Finds other live workspaces whose open drafts touch files or directory
prefixes you plan to change. It never returns file contents.

- Arguments: required `repo` and `paths` (1-64); optional `line` (default
  `main`), `include_own` (default false), `limit` (1-200, default 50), and
  `cursor`.
- Result: `line`, grouped `overlaps` with workspace, owner, session, work item,
  draft age, lease and paths, plus `next`. Keep paging with `cursor`.
- Errors: requires the repository drafts scope; otherwise returns `permission_denied`.

### `graft_review_queue`

Lists landed changesets on a line that still need a passing review.

- Arguments: required `repo` and `line`; optional `since_lsn`, `path_prefix`,
  `max_lines`, and `limit` (1-1,000, default 50).
- Result: bounded `items` with changeset, position, journal LSN, author, touched
  paths, and changed-line count, plus `next_lsn` for the next page.
- Errors: invalid lines, paths, limits, or cursors are typed.

### `graft_get_attestations`

Lists attestations for one changeset or a bounded line-position range.

- Arguments: required `repo`, plus either `changeset` or `line`, `from_pos`, and
  `to_pos`; optional `kinds`, `limit` (1-1,000, default 50), and `cursor`.
- Result: bounded `attestations` and `next`. Keep paging with `cursor`.
- Errors: invalid selectors, kinds, limits, and cursors are typed.

### `graft_get_land_checks`

Lists the effective check state of landed changesets on a line.

- Arguments: required `repo` and `line`; optional `from_pos`, `limit` (1-1,000,
  default 50), and `cursor`.
- Result: bounded `rows` with position, changeset, state, and optional revert,
  plus `next`. Keep paging with `cursor`.
- Errors: invalid lines, positions, limits, and cursors are typed.

### `graft_attest`

Records a check, review, or approval outcome for a changeset.

- Arguments: required `repo`, `changeset`, `kind`, `check`, and `status`;
  optional display name `by` and `url`.
- Result: `{"changeset": "<id>", "recorded": true}`. The recorded attestation is not returned.
- Errors: invalid changesets, kinds, statuses, or oversized fields are typed.

## Workspace and draft tools

### `graft_workspace`

Opens, reads, renews, or closes a server-side workspace.

- Arguments: required `repo` and `action` (`open`, `get`, `renew`, `close`).
  `name` is required except when opening; `line`, `at`, and `lease_ms` apply to
  open/renew, and `keep_drafts` applies to close.
- Result: the workspace view (`name`, `line`, `base`, `head`, owner,
  attribution, and lease), or close confirmation.
- Errors: invalid action-specific arguments, missing workspaces, or contention
  are typed errors.

### `graft_commit`

Creates a draft on a workspace from inline file changes or current
working-copy changes.

- Arguments: required `repo`, `workspace`, and `message`; `files` contains up
  to 256 `{path, op, content, encoding, kind}` entries and at most 1 MiB of
  content. `from_working_copy` selects current local changes. Optional `parent`
  and `authored_at_ms` make retries deterministic.
- Result: draft changeset id, `parent`, and `authored_at_ms`.
- Errors: invalid content/path data, `needs_working_copy`, `stale_base`, or
  workspace errors are typed.

### `graft_sync`

Rebases a workspace stack onto its line tip or a named target.

- Arguments: required `repo` and `workspace`; optional `onto`.
- Result: updated workspace/base/head and any rebased draft ids.
- Errors: `conflict` reports the target and conflicting paths; contention and
  missing refs are typed.

### `graft_land`

Lands a workspace stack by compare-and-swap onto one line.

- Arguments: required `repo` and `workspace`; optional `head`, `line`,
  `squash`, merge mode (`line` default or `file`), `check` (default true), and
  `merged_from` for a resolved line merge.
- Result: landed changeset id, line, previous tip, and pre-land summary.
- Errors: `stale_base` means synchronize and retry; `conflict` supplies paths;
  `contended` is retryable. The pre-land check never runs a build or test.

### `graft_conflicts`

Previews a workspace stack's conflicts against a target without moving refs.

- Arguments: required `repo` and `workspace`; optional `onto`, `limit` (1-64,
  default 16), and `cursor`.
- Result: target, expected workspace head, `conflicts` with bounded markers,
  and `next`. Keep paging with `cursor`.
- Errors: invalid targets and workspace state are typed.

### `graft_resolve`

Rebases a conflicted stack using caller-provided resolutions.

- Arguments: required `repo`, `workspace`, `onto`, and `resolutions` using the
  same file-change shape as `graft_commit`; optional `expected_head` protects
  the update with compare-and-swap.
- Result: updated workspace and rebased draft ids.
- Errors: incomplete or stale resolutions return `conflict` or `stale_base`.

### `graft_revert`

Creates a draft that inverses a changeset, or lands the inverse of a change
that is already on a line.

- Arguments: required `repo` and `changeset`; optional `onto` and `workspace`.
  `land` names a line instead: the server builds the inverse and lands it on
  that line in the same call, and `onto` and `workspace` are not allowed with
  it. The call needs `read` and `land:<line>` on the named repository (a
  wildcard repository scope does not do), not `write`. The changeset must be
  on the line.
- Result: new draft changeset id and workspace information. With `land`: the
  landed revert's `id`, the `reverted` changeset, the `line`, and
  `landed: true`.
- Errors: overlapping inverse changes return `conflict`; unknown changesets
  and invalid workspace state are typed. With `land`, a change the line has
  already had undone is `invalid_change` (`revert-empty`), which a caller that
  wants the change gone can take as done. A server that does not land the
  revert (an older server ignores `land`) is `invalid_change`
  (`revert-not-landed`): the tool checks the line and never reports an
  unlanded revert as landed.

### `graft_pick`

Creates a draft that reapplies a landed changeset.

- Arguments: required `repo` and `changeset`; optional `onto`, `workspace`,
  and merge mode (`line` default or `file`).
- Result: new draft changeset id and workspace information.
- Errors: overlapping changes return `conflict`; unknown changesets and
  invalid workspace state are typed.

## Ref tools

### `graft_line_create`

Creates a new line at a changeset without overwriting an existing line.

- Arguments: required `repo`, `name`, and `from`.
- Result: line name and target changeset.
- Errors: an existing line is `already_exists`; invalid names or refs are
  typed.

### `graft_merge`

Merges one line into another while recording a merge point.

- Arguments: required `repo` and source line `src`; optional target `into`
  (default `main`), source `at`, `message`, and merge mode (`line` default or
  `file`).
- Result: landed changeset, source and target line information, and merge
  point.
- Errors: conflicts return `conflict`; stale or contended target updates are
  typed and never move two refs at once.

### `graft_repo_create`

Creates a repository.

- Arguments: required `repo`, the new repository's name.
- Result: the repository name.
- Errors: without `repos:admin` (or the repository's admin) the call is
  `permission_denied`. A repository that exists is a success. The tool is
  unavailable where the launcher provides no repository administration.
  With `repos:admin`, the creator then administers the repository.

### `graft_mirror_add`

Binds a repository to an upstream git URL and its branches.

- Arguments: required `repo`, `upstream` (on the server's allowlist) and
  `lines` (`branch`, `line`, optional `direction`: `follow`, `export` or
  `both`); optional `interval_s`, `disabled` and `start_at` (a 40-hex git
  commit to import from; absent walks all history).
- Result: the mirror row. It says whether a credential is set, never the
  credential.
- Errors: needs `mirror:bind`, held by the server operator and `oversight`-kind
  tokens; an ordinary `agent` token gets `permission_denied`.

### `graft_mirror_credential`

Sets (or, from an empty file, clears) a mirror's upstream credential.

- Arguments: required `repo`, `upstream` and `credential_file`, a path on
  the host running this MCP server.
- Result: the mirror row with `credential_set` and `kek_id`. The file's
  contents never appear in an argument, result or log; an unreadable or
  oversized file is `invalid_argument`, naming the path only.
- Errors: needs `mirror:bind` (the server operator or an `oversight`-kind token), else
  `permission_denied`.

### `graft_mirror_set`

Enables or disables a mirror, or changes its lines or poll interval.

- Arguments: required `repo` and `upstream`; optional `enabled`, `lines`
  and `interval_s`, plus `start_at` (set once; see `graft_mirror_add`).
  Unnamed fields keep their value.
- Result: the updated row. The tool reads the row's version and writes
  with it, so a concurrent change is a typed conflict.
- Errors: needs the repository's admin; changing an export line needs
  `mirror:export`.

### `graft_mirror_status`

One mirror's settings and the mirror service's last poll status (typed
`error_code`, lag, backoff).

- Arguments: required `repo` and `upstream`.
- Result: the row; never a credential.

### `graft_mirror_list`

Lists mirrors of a repository, or of every repository the caller can read.

- Arguments: required `repo` (`*` for every repository the caller can
  read); optional `enabled`, `limit` (1 to 100, default 20) and
  `page_token`.
- Result: `mirrors` and `next_page_token`; never a credential.

### `graft_mirror_remove`

Removes a mirror. Its lines stay closed to lands unless `clear_followed`
is set.

- Arguments: required `repo` and `upstream`; optional `clear_followed`.
- Result: the lines whose markers were cleared.
- Errors: needs `mirror:bind` (the server operator or an `oversight`-kind token), else
  `permission_denied`.

### `graft_mirror_purge`

Requests deletion of a removed or disabled mirror's local data. The graft
repository, its lines and history are untouched.

- Arguments: required `repo` and `upstream`; optional `client_request_id`.
- Result: the purge request.
- Errors: needs `mirror:bind` (the server operator or an `oversight`-kind token), else
  `permission_denied`.

### `graft_batch_cut`

Requests a batch PR of a line's lands.

- Arguments: required `repo` and `line`; optional `base`, `excludes` (full
  changeset ids) and `client_request_id`. Leave `base` unset: the service
  cuts at the base line's tip and answers `unsupported` to a chosen base
  today.
- Result: the request. The tool makes one `client_request_id` per call
  and reuses it when it retries an unavailable server, so a retry returns
  the request the first attempt recorded. If the server stays unavailable
  the error names the key; pass it back to retry the same request.
- Errors: needs the repository's admin or `mirror:export` (an `oversight`
  token holds the latter); a batch already open on the line is
  `batch_open`.

### `graft_batch_status`

The open batch of a line: its request, PR and state.

- Arguments: required `repo` and `line`.
- Result: `batch`, or null when none is open.

### `graft_batch_list`

A repository's batch history.

- Arguments: required `repo`; optional `line`, `limit` (1 to 100, default
  20) and `page_token`.
- Result: `batches` and `next_page_token`.

### `graft_batch_cancel`

Cancels a stuck batch or other mirror request and frees its line: a cut
no mirror service will finish, or a batch whose PR was closed by hand.

- Arguments: required `repo` and `id` (the request's id).
- Result: the request, `failed` with error code `cancelled` if it was
  still live, and a cut's batch `settled`. A service still running it is
  refused when it next reports.
- Errors: needs `mirror:bind` (the server operator or an `oversight`-kind token), else `permission_denied`;
  a request that holds nothing is refused (`mirror-request-state`).

The mirror and batch tools are unavailable where the launcher provides no
mirror service: a local repository, or a server started without one. They
**are** installed on the server's own `/mcp` mount.

One tool differs by mount. `graft_mirror_credential` reads a file from the
host, so the HTTP mount refuses it before touching the filesystem: there is
no way to probe for a file's existence over `/mcp`. Over `/mcp`, seed a
private upstream's credential from inside the server with
`graft-server admin mirror credential <repo> <upstream>` (the value on
standard input), or use `graft repo mirror credential --from-file` from a
host that can reach the server, or run `graft mcp` over stdio where a file
path is allowed.

### `graft_tag`

Creates an immutable tag at a changeset.

- Arguments: required `repo`, `name`, and `at`; `tags/` is added when absent.
- Result: tag name and target changeset.
- Errors: an existing tag is `already_exists`; invalid names or refs are
  typed. Tags never move.

## See also

- [Agent guide](../agents.md)
- [Server guide](server.md)
- [CLI reference](cli.md)
- [Git migration and mirrors](git-migration.md)
- [Safety](safety.md)
