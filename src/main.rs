use std::path::PathBuf;
use std::time::Duration;

use dre_agent::{Cloud, Error, Executor, serve_once, serve_one};

const USAGE: &str = "\
dre-agent: runs DRE Cloud jobs inside your network with the dre CLI.

Usage: dre-agent [--once]

  --once  poll without waiting, run every job Cloud has, then exit 0 (for GitHub Actions, cron,
          Lambda or Databricks jobs). Exits non-zero on an enrol, auth or network failure.

Environment:
  DRE_CLOUD_URL          DRE Cloud's address (required)
  DRE_AGENT_KEY          this agent's key; else read from DRE_AGENT_KEY_FILE
  DRE_AGENT_ENROL_TOKEN  one-time token: enrols, saves the key to DRE_AGENT_KEY_FILE
  DRE_AGENT_KEY_FILE     where the key is kept (default: ~/.dre-agent/key)
  DRE_AGENT_NAME         the name Cloud shows (default: the host name)
  DRE_BIN                the dre binary (default: dre on PATH)
  DRE_AGENT_GIT_TIMEOUT_SECS  longest a git fetch or checkout may take (default: 300)
  DRE_AGENT_JOB_TIMEOUT_SECS  longest each dre invocation may take (default: 3600)
  DRE_AGENT_TARGET_PATH  keep each run's folder here (dre's target path layout), so Cloud can
                         show past outputs; without it runs keep nothing
Warehouse and delivery credentials are read by dre from this environment and never leave it.";

fn main() {
    if std::env::args()
        .nth(1)
        .is_some_and(|a| a == "--help" || a == "-h")
    {
        println!("{USAGE}");
        return;
    }
    if std::env::args()
        .nth(1)
        .is_some_and(|a| a == "--version" || a == "-V")
    {
        println!("dre-agent {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(a) = args.iter().find(|a| *a != "--once") {
        eprintln!("dre-agent: unknown argument {a}\n\n{USAGE}");
        std::process::exit(2);
    }
    let once = !args.is_empty();
    if let Err(e) = serve(once) {
        eprintln!("dre-agent: {e}");
        std::process::exit(1);
    }
}

fn serve(once: bool) -> Result<(), Error> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let base = env("DRE_CLOUD_URL").ok_or("DRE_CLOUD_URL is not set (see --help)")?;
    let key_file = env("DRE_AGENT_KEY_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env("HOME").unwrap_or_else(|| ".".into())).join(".dre-agent/key")
        });
    let key = match (
        env("DRE_AGENT_KEY"),
        std::fs::read_to_string(&key_file).ok(),
    ) {
        (Some(k), _) => k,
        (None, Some(k)) if !k.trim().is_empty() => k.trim().to_string(),
        _ => {
            let token = env("DRE_AGENT_ENROL_TOKEN")
                .ok_or("no agent key: set DRE_AGENT_ENROL_TOKEN to enrol (see --help)")?;
            let name = env("DRE_AGENT_NAME")
                .or_else(|| env("HOSTNAME"))
                .unwrap_or_default();
            let key = Cloud::enrol(&base, &token, &name)?;
            save_key(&key_file, &key)?;
            eprintln!("dre-agent: enrolled; key saved to {}", key_file.display());
            key
        }
    };
    let cloud = Cloud::new(&base, &key);
    let mut executor = Executor::new(env("DRE_BIN").unwrap_or_else(|| "dre".into()));
    executor.target_path = env("DRE_AGENT_TARGET_PATH").map(PathBuf::from);
    for (key, limit) in [
        ("DRE_AGENT_GIT_TIMEOUT_SECS", &mut executor.git_timeout),
        ("DRE_AGENT_JOB_TIMEOUT_SECS", &mut executor.job_timeout),
    ] {
        if let Some(v) = env(key) {
            let secs = v.parse::<u64>().ok().filter(|s| *s > 0);
            let secs = secs.ok_or(format!("{key} must be a whole number of seconds above 0"))?;
            *limit = Duration::from_secs(secs);
        }
    }
    if once {
        let cloud = cloud.with_wait(Duration::ZERO);
        let ran = serve_once(&cloud, &executor)?;
        eprintln!("dre-agent: ran {ran} job(s); no more from {base}");
        return Ok(());
    }
    eprintln!(
        "dre-agent {}: waiting for jobs from {base}",
        env!("CARGO_PKG_VERSION")
    );
    loop {
        if let Err(e) = serve_one(&cloud, &executor) {
            eprintln!("dre-agent: {e}; retrying in 5s");
            std::thread::sleep(Duration::from_secs(5));
        }
    }
}

fn save_key(path: &std::path::Path, key: &str) -> Result<(), Error> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    std::io::Write::write_all(&mut opts.open(path)?, key.as_bytes())?;
    Ok(())
}
