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
  `dre validate --json --live --select <report>` once, with a `--select` per entry of
  `reports`, and reports its diagnostics (see Validate below).
- `commit`: the commit Cloud pinned for the job (the head of the workspace's branch). The agent
  fetches just that commit from `repo_url` with its own git credentials.
- `files`: written into the checkout before `dre` runs. Paths are relative to the project
  root; an absolute path, `..`, anything under `.git/` or a path through a symlink leading out
  of the checkout fails the job.
- `report` must not start with `-`. A `validate` job has `reports` (a non-empty list of names,
  none starting with `-`) and no `report`; the agent refuses the job otherwise.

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
- `rows`: the sum of every result set's row count; `bindings` come from `dre`'s
  `run_results.json` files.
- `error`: the first Binding's error, else a short agent-side reason.
- `outputs`: what the preview streamed (`name` as in the upload's `path`); empty for a run.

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
`code` and `message` are as `dre` gives them. Its `line` is dropped. `dre`'s diagnostics don't
name a report, so `report` is always null. Nothing else of `dre`'s output is sent. At most 500
entries, each message cut to 2000 characters.

The agent retries a failed result post three times, 5 seconds apart, then drops it; Cloud should
time out a job it handed out and got no result for. `dre` and `git` run without the agent's own
`DRE_AGENT_KEY` and `DRE_AGENT_ENROL_TOKEN` in their environment.
