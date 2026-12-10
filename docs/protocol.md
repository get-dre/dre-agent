# dre-agent wire protocol (v1)

The agent talks to DRE Cloud over HTTPS, always outbound: it asks for work, Cloud never calls
it. This passes corporate proxies and needs no inbound firewall rule. Bodies are JSON
(`Content-Type: application/json`) unless stated. Every call except enrolling carries
`Authorization: Bearer <agent_key>`. A 4xx or 5xx answer is an error; the agent retries the
poll after 5 seconds.

## Enrol: `POST /agent/enrol`

Once, with the one-time token an admin made in Cloud. Cloud stores only the token's hash and
burns it on use.

```json
{"token": "<one-time token>", "name": "prod-agent-1", "version": "0.1.0"}
```

Answer `200`:

```json
{"agent_id": "agt_...", "agent_key": "<secret>"}
```

The agent saves `agent_key` to `DRE_AGENT_KEY_FILE` (mode 0600) or takes it from
`DRE_AGENT_KEY`. Cloud should store the key's hash only. A bad or used token: `401`.

## Wait for a job: `GET /agent/jobs?wait=30s`

Cloud holds the request open up to `wait`. Answer `204` (no body) when no job came; `200` with a
job when one did. Once Cloud hands a job out it belongs to this agent.

```json
{
  "id": "job_123",
  "kind": "preview",
  "repo_url": "https://github.com/acme/reports.git",
  "commit": "9f2c1e...40 hex",
  "report": "ar_aging_emea",
  "files": [
    {"path": "reports/self_serve/ar_aging_emea.yml", "content": "extends: ar_aging\n..."}
  ]
}
```

- `kind`: `preview` runs `dre run --select <report> --no-deliver`; `run` runs
  `dre run --select <report>` and delivers from inside the network; `validate` runs
  `dre validate --json --live --log-format json --select <report>` once, with a `--select` per entry of
  `reports`, and reports its diagnostics (see Validate below); `schedule_ls` runs
  `dre schedule ls --output json` and returns its document; `scheduled` runs a command from the
  commit's own schedules (see Schedules below).
- `commit`: the commit Cloud pinned for the job (the head of the workspace's branch). The agent
  fetches just that commit from `repo_url` with its own git credentials.
- `files`: written into the checkout before `dre` runs. Paths are relative to the project
  root; an absolute path, `..`, anything under `.git/` or a path through a symlink leading out
  of the checkout fails the job.
- `vars` (optional, `run` and `preview`): values for `var()`, `{"as_of": "2026-10-31"}`; each
  becomes `--var=<name>=<value>` after `--select`. A name that is empty or holds `=` fails the job.
- `report` must not start with `-`. A `validate` job has `reports` (a non-empty list of names,
  none starting with `-`) and no `report`; the agent refuses the job otherwise.

### Polling once: `dre-agent --once`

For GitHub Actions, cron, Lambda or Databricks jobs. The agent sends `GET /agent/jobs?wait=0s`
(no long wait), runs and reports each job it gets, and polls again until Cloud answers `204`;
then it exits 0. A poll, enrol or auth error exits non-zero at once (no retry loop). Otherwise
it is the same code path as the long-lived loop. It signs in with `DRE_AGENT_KEY` or
`DRE_AGENT_KEY_FILE`; the enrol token is only for the first, key-saving run.

## Preview outputs: `POST /agent/jobs/{id}/outputs?path=<name>`

Previews only, one call per output file, before the result. `Content-Type:
application/octet-stream`, `Transfer-Encoding: chunked` (streamed from disk, never buffered).
`path` is the file's path under dre's `target/run/` (`<report>/<set>/runs/<run id>/<file>`),
percent-encoded. Cloud relays the bytes to the browser and keeps
nothing. The agent sends nothing when the outputs add up to over 50 MB; the result says
`failed` then.

## Result: `POST /agent/jobs/{id}/result`

Last call of every job, success or not. Metadata only: never rows, never `dre`'s console
output, never the agent's environment.

```json
{
  "outcome": "succeeded",
  "started_at": "2026-11-29T01:00:00Z",
  "duration_ms": 5321,
  "rows": 42,
  "error": null,
  "bindings": [
    {"report": "ar_aging_emea", "set": null, "status": "succeeded",
     "started_at": "2026-11-29T01:00:02Z", "duration_ms": 1200, "rows": 42,
     "error": null, "error_code": null}
  ],
  "outputs": [{"name": "ar_aging_emea.xlsx", "size": 18234}]
}
```

- `outcome`: `succeeded`, or the first non-succeeded Binding status from `dre`
  (`failed`, `cancelled`, `timed_out`), else `failed` (a checkout error, a refused job, the
  preview cap, `dre` exiting non-zero with no results).
  The agent itself reports `timed_out` (with `error` like `dre timed out after 3600 s` or
  `git timed out after 300 s`) when a `dre` invocation or a git fetch or checkout outlives its
  limit and is killed with its process group (`DRE_AGENT_JOB_TIMEOUT_SECS`,
  `DRE_AGENT_GIT_TIMEOUT_SECS`); `bindings` and `outputs` are then empty.
- `rows`: the sum of every result set's row count; `bindings` come from `dre`'s
  `run_results.json` files. Each Binding's `run` is its run folder under `target/run/`
  (`<report>/<set>/runs/<run id>`).
- `error`: the first Binding's error, else a short agent-side reason.
- `outputs`: what the preview streamed (`name` as in the upload's `path`); empty for a run.

## Past outputs: `run_outputs`

`{"id": "fetch_...", "kind": "run_outputs", "repo_url", "commit", "runs": ["<report>/<set>/runs/<run id>", ...], "file"?: "<path>"}`.
Cloud asks for a past run's files while someone looks at it; the job lives in Cloud's memory
only. The agent reads the run folders it keeps under `DRE_AGENT_TARGET_PATH` (dre's target path
layout: `<target>/run/<report>/<set>/runs/<run id>/`). With that set, a `run` or `scheduled` job
copies each of its run folders there and writes the Binding folder's `current`, as `dre` does.

- Without `file`: the result lists every file of the folders, `run_results.json`, `dre.log`
  and `held.json` left out, as `outputs` (`name` is the path under `run/`). No checkout.
- With `file` (a path under `run/` inside one of `runs`): the agent streams it through
  `POST /agent/jobs/{id}/outputs?path=<file>`, then posts the result. Cloud relays it to the
  browser and keeps nothing; a file over the 50 MB transit cap fails.
- Destination fallback: a kept run also notes, in `<target>/delivered/<run folder>.json`, its
  files that a `local` destination wrote to an absolute path. Once the run folder is pruned, the
  agent lists and streams those files from where they were delivered, while each is still there
  at the size it was delivered. Other destinations (buckets, volumes, chat, mail) have no
  read-back in dre's plugin protocol, so their files are `gone` with the folder.
- `outcome` is `gone` when neither the folder nor the destination has a file any more, `failed`
  for a path outside the run's folders or an agent without `DRE_AGENT_TARGET_PATH`.

## Re-produce: `reproduce`

`{"id", "kind": "reproduce", "repo_url", "commit", "report", "set"?, "file"?, "files": [...]}`.
Someone asked to see a past run's file that is gone everywhere. The agent runs
`dre run --select <report> [--set <set>] --no-deliver` on today's data, as a preview does, and
streams `file` (a path inside the new run folder, e.g. `sales.xlsx`), or every file without it,
through `POST /agent/jobs/{id}/outputs`. Nothing is delivered or kept. `failed` when the run
makes no such file any more.

## Validate

A `validate` job's result has the usual fields plus `validation`, with empty `bindings` and
`outputs`. `outcome` is `succeeded` when `dre` exits 0 and reports no errors, else `failed`
(`error` says how many errors, or the exit status when `dre` printed no readable document).

```json
"validation": [
  {"report": null, "path": "reports/ar.yml", "severity": "error",
   "code": "unknown-column", "message": "no column amount"}
]
```

Mapped from the `diagnostics` of `dre validate --json` (`dre/validate/v1`): `path` is its
`file` (project-relative, `/`-separated; null when none), `severity` is `error` or `warning`,
`code` and `message` are as `dre` gives them (any other `severity` is sent as `error`). Its
`line` is dropped. `dre`'s diagnostics don't name a report, so their `report` is null.

The document holds the static checks only. The live check's results follow it on stdout as
`dre/events/v1` events, one per line: each `binding_end` whose `status` is `failed`,
`cancelled` or `timed_out` adds an `error` entry with `report` set to its report, `path` null,
`code` its `error_code` and `message` its `error` (prefixed `set <name>: ` for a Set's binding):

```json
{"report": "ar_aging_emea", "path": null, "severity": "error", "code": "query-failed",
 "message": "set north: query `sales` doesn't return `category`"}
```

Nothing else of `dre`'s output is sent. At most 500 entries, each `message`, `code` and `path`
cut to 2000 characters.

## Schedules

`schedule_ls`: `{"id", "kind": "schedule_ls", "repo_url", "commit", "files": [...], "from"?, "to"?}`.
The agent runs `dre schedule ls --output json` in the checkout, with `--from=<from>` and
`--to=<to>` only when the job carries them (RFC 3339 strings). The result has the usual fields
plus `schedule`: the document `dre` printed (`dre_schedule_version`, `window`, `schedules`,
`occurrences`, `problems`, ...), unchanged, with empty `bindings` and `outputs`. It holds
schedule names, reports, times and commands, never rows. `outcome` is `succeeded` when `dre`
exits 0 with a JSON document, else `failed` (`error`: `dre schedule ls <exit status>`). A
document over 1 MB serialized fails the job and `schedule` is omitted.

`scheduled`: `{"id", "kind": "scheduled", "repo_url", "commit", "command": ["build", "--schedule", "nightly"]}`.
It carries no `files` (a job with any is refused): the command must come from the analysts'
own commit, and a written file could add a schedule.
`command` is the arguments after `dre`, in the form of an occurrence's `invocation.argv`
without its leading `dre`. Before running, the agent lists this commit's schedules itself
(`dre schedule ls --output json` over now minus 1 day to now plus 1 day, whole and with
`--split`) and refuses unless `command` equals one occurrence's `argv[1..]` exactly: `outcome`
`failed`, `error` `command not in this commit's schedules` (or `dre schedule ls <exit status>`
when `dre` can't list them), and `dre` never runs it. An occurrence whose `argv` holds anything
but strings matches no command. Otherwise
it runs `dre <command...> --target-path target` like a `run` job (it delivers) and the result
has `bindings` and `rows` from the `run_results.json` files. No outputs are streamed.
The `DRE_RUN_AT` and `DRE_RUN_DATE` of the occurrence are not set; `dre` uses the current time.

The agent retries a failed result post three times, 5 seconds apart, then drops it; Cloud should
time out a job it handed out and got no result for. A job the agent can't read (an unknown
`kind`, a field of the wrong type) still gets a `failed` result, `error` starting `refused job`,
when it has an `id`. `dre` and `git` run without the agent's own `DRE_AGENT_KEY`,
`DRE_AGENT_ENROL_TOKEN` and `DRE_AGENT_KEY_FILE` in their environment, and `dre` also without
the `GIT_CONFIG*` variables the agent fetches with.
