# dre-agent

Runs DRE Cloud jobs inside your network. The agent asks DRE Cloud for work over outbound HTTPS,
checks out your DRE project at the commit the job names, adds the job's self-serve report YAML,
and runs the [`dre`](https://github.com/get-dre/dre) CLI. Runs deliver straight from your network
(Slack, email, S3, ...). Previews render without delivering and stream their outputs to your
browser through Cloud (50 MB cap), validations check report definitions against your warehouse and return diagnostics only, schedule listings return `dre schedule ls`'s document, scheduled runs execute only a command your commit's schedules list, and the checkout is deleted after every job.

Cloud gets metadata only: start time, outcome, row counts, duration, errors. Warehouse and
delivery credentials stay in the agent's environment (or your secret manager, via `env_var()`
in your profiles) and are never sent to Cloud. The wire protocol is in
[docs/protocol.md](docs/protocol.md).

## Run it

```sh
docker build -t dre-agent .
docker run -d --name dre-agent \
  -e DRE_CLOUD_URL=https://cloud.example.com \
  -e DRE_AGENT_ENROL_TOKEN=<one-time token from Cloud> \
  -e DRE_PROFILES_DIR=/profiles -v "$PWD/profiles:/profiles:ro" \
  -e WAREHOUSE_TOKEN=... \
  -v dre-agent-home:/home/agent \
  dre-agent
```

The first start swaps the enrol token for an agent key and saves it in the volume; later starts
reuse it (or set `DRE_AGENT_KEY`). The agent fetches your project with plain `git`, so give it
read access to the repo the usual way (a deploy key, a credential helper). `dre-agent --help`
lists every setting.

The image bundles a pinned `dre`, `0.14.0-alpha.3` by default:
`docker buildx build --platform linux/amd64,linux/arm64 --build-arg DRE_VERSION=0.14.0-alpha.3 .`
Self-serve reports built on `extends:` need `dre` 0.14.0 or later; until 0.14.0 is out the image uses the pre-release `0.14.0-alpha.3`.

## Past outputs

Set `DRE_AGENT_TARGET_PATH` to a folder the agent keeps (a volume, in a container) and each run
copies its run folder there, in dre's own layout (`<path>/run/<report>/<set>/runs/<run id>/`).
Cloud then shows a past run's files by asking the agent to read them from that folder; they
never leave your network except to the person viewing them, and Cloud stores none of it. Prune
it as you like: files a `local` destination wrote to an absolute path are then read from there,
and anything else shows as "no longer available", where a person may re-produce it (run again on
today's data, delivered nowhere). Without it, runs keep nothing.

## Time limits

A hung warehouse or git server can't block the agent forever. When a child outlives its limit,
the agent kills it and everything it started, and posts the job as `timed_out`.

| Variable | Default | Limit on |
| --- | --- | --- |
| `DRE_AGENT_GIT_TIMEOUT_SECS` | `300` | each git step of the checkout (fetch, checkout) |
| `DRE_AGENT_JOB_TIMEOUT_SECS` | `3600` | each `dre` invocation (run, validate, schedule ls) |

Unix only (the image is Linux): the child runs in its own process group, which is killed whole.

## Run it from a scheduler: `--once`

`dre-agent --once` polls Cloud without waiting (`GET /agent/jobs?wait=0s`), runs every job it
gets, and exits 0 when Cloud answers 204. It exits non-zero when enrolling, signing in or
reaching Cloud fails. Use it where a long-lived process doesn't fit: GitHub Actions, cron,
Lambda, a Databricks job. A timer poll is just your own scheduler running `--once`.

`--once` signs in with an existing key: set `DRE_AGENT_KEY` (from your CI's secret store) or
point `DRE_AGENT_KEY_FILE` at a kept file. A one-time enrol token is burned on use, so enrol
once where the key can be kept (`DRE_AGENT_ENROL_TOKEN=... dre-agent --once`, key saved to
`~/.dre-agent/key`) and store that key as the secret. The key never appears in the agent's
logs or in the environment of `dre` and `git`.

[examples/github-actions.yml](examples/github-actions.yml) is a ready workflow: `workflow_dispatch`
plus a `schedule` timer, running the `getdre/dre-agent` image with `--once`, the key and the
warehouse and delivery credentials from repository secrets. DRE Cloud's GitHub App needs
*Actions: write* on that repository to send the `workflow_dispatch`; Cloud dispatches at most
once a minute, when a job is queued and no long-lived agent polled in the last minute.

## Develop

```sh
cargo test        # against a fake Cloud and a fake dre
```

## License

Apache-2.0
