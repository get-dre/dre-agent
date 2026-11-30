# dre-agent

Runs DRE Cloud jobs inside your network. The agent asks DRE Cloud for work over outbound HTTPS,
checks out your DRE project at the commit the job names, adds the job's self-serve report YAML,
and runs the [`dre`](https://github.com/get-dre/dre) CLI. Runs deliver straight from your network
(Slack, email, S3, ...). Previews render without delivering and stream their outputs to your
browser through Cloud (50 MB cap), validations check report definitions against your warehouse and return diagnostics only, and the checkout is deleted after every job.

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

The image bundles a pinned `dre`, `0.14.0-alpha.1` by default:
`docker buildx build --platform linux/amd64,linux/arm64 --build-arg DRE_VERSION=0.14.0-alpha.1 .`
Self-serve reports built on `extends:` need `dre` 0.14.0 or later; until 0.14.0 is out the image uses the pre-release `0.14.0-alpha.1`.

## Develop

```sh
cargo test        # against a fake Cloud and a fake dre
```

## License

Apache-2.0
