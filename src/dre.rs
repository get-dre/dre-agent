//! Running the `dre` CLI and reading what it did from its `run_results.json` files.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use serde::{Deserialize, Serialize};

use crate::cloud::Error;

/// Where `dre` writes, relative to the checkout: kept inside it so it's deleted with it.
pub const TARGET: &str = "target";

/// One Binding's metadata, as Cloud's ledger keeps it.
#[derive(Debug, Serialize)]
pub struct Binding {
    pub report: String,
    pub set: Option<String>,
    pub status: String,
    pub started_at: String,
    pub duration_ms: u64,
    pub rows: u64,
    pub error: Option<String>,
    pub error_code: Option<String>,
}

pub struct Run {
    pub status: ExitStatus,
    pub bindings: Vec<Binding>,
    /// Every file the outputs wrote, relative to the checkout.
    pub files: Vec<PathBuf>,
}

impl Run {
    pub fn outcome(&self) -> String {
        if self.status.success() && self.bindings.iter().all(|b| b.status == "succeeded") {
            return "succeeded".into();
        }
        let other = self
            .bindings
            .iter()
            .map(|b| b.status.as_str())
            .find(|s| *s != "succeeded");
        other.unwrap_or("failed").to_string()
    }

    /// The first Binding's error, else the exit status. Never `dre`'s console output, which
    /// stays in the agent's own log.
    pub fn error(&self) -> Option<String> {
        if let Some(e) = self.bindings.iter().find_map(|b| b.error.clone()) {
            return Some(e);
        }
        (self.outcome() != "succeeded").then(|| format!("dre {}", self.status))
    }
}

/// `dre run --select <report> [--no-deliver] --target-path target` in `dir`. Its console
/// output goes to the agent's stderr.
pub fn run(bin: &Path, dir: &Path, report: &str, preview: bool) -> Result<Run, Error> {
    let mut cmd = Command::new(bin);
    cmd.current_dir(dir).args(["run", "--select", report]);
    if preview {
        cmd.arg("--no-deliver");
    }
    // The agent's own key stays with the agent: a job's YAML can't read it with env_var().
    cmd.env_remove("DRE_AGENT_KEY")
        .env_remove("DRE_AGENT_ENROL_TOKEN");
    cmd.args(["--target-path", TARGET])
        .stdout(std::io::stderr());
    let status = cmd
        .status()
        .map_err(|e| format!("could not start {}: {e}", bin.display()))?;

    let mut found = Vec::new();
    find_results(&dir.join(TARGET).join("run"), &mut found);
    found.sort();
    let mut run = Run {
        status,
        bindings: Vec::new(),
        files: Vec::new(),
    };
    for path in found {
        let r: RunResults = serde_json::from_slice(&std::fs::read(&path)?)?;
        run.bindings.push(Binding {
            report: r.report,
            set: r.set,
            status: r.status,
            started_at: r.started_at,
            duration_ms: r.duration_ms,
            rows: r.result_sets.iter().map(|s| s.rows).sum(),
            error: r.error,
            error_code: r.error_code,
        });
        run.files.extend(r.outputs.into_iter().map(|o| o.path));
    }
    Ok(run)
}

fn find_results(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            find_results(&path, found);
        } else if path.file_name().is_some_and(|n| n == "run_results.json") {
            found.push(path);
        }
    }
}

/// The part of dre's `run_results.json` (dre/run-results/v2) the agent reads.
#[derive(Deserialize)]
struct RunResults {
    report: String,
    set: Option<String>,
    status: String,
    error: Option<String>,
    error_code: Option<String>,
    started_at: String,
    duration_ms: u64,
    #[serde(default)]
    result_sets: Vec<ResultSet>,
    #[serde(default)]
    outputs: Vec<RunOutput>,
}

#[derive(Deserialize)]
struct ResultSet {
    rows: u64,
}

#[derive(Deserialize)]
struct RunOutput {
    path: PathBuf,
}
