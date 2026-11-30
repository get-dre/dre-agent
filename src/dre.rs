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

/// One diagnostic, as Cloud shows it. Only definition-level fields: no rows, no console output.
#[derive(Debug, PartialEq, Serialize)]
pub struct Diagnostic {
    /// `dre`'s diagnostics don't name a report, so this stays null.
    pub report: Option<String>,
    pub path: Option<String>,
    pub severity: String,
    pub code: Option<String>,
    pub message: String,
}

pub const MAX_DIAGNOSTICS: usize = 500;
pub const MAX_MESSAGE: usize = 2000;

/// What `dre validate --json` said.
pub struct Validation {
    pub status: ExitStatus,
    /// `None` when `dre` printed no readable `dre/validate/v1` document.
    pub document: Option<Vec<Diagnostic>>,
    pub errors: u64,
}

impl Validation {
    pub fn outcome(&self) -> &'static str {
        if self.status.success() && self.document.is_some() && self.errors == 0 {
            "succeeded"
        } else {
            "failed"
        }
    }

    pub fn error(&self) -> Option<String> {
        if self.document.is_none() {
            return Some(format!("dre validate {}", self.status));
        }
        (self.outcome() != "succeeded").then(|| match self.errors {
            0 => format!("dre validate {}", self.status),
            n => format!("validation found {n} error(s)"),
        })
    }
}

/// `dre validate --json --live --select <report>...` in `dir`. Stdout is the JSON document;
/// stderr goes to the agent's stderr.
pub fn validate(bin: &Path, dir: &Path, reports: &[String]) -> Result<Validation, Error> {
    let mut cmd = Command::new(bin);
    cmd.current_dir(dir).args(["validate", "--json", "--live"]);
    for r in reports {
        cmd.args(["--select", r]);
    }
    cmd.env_remove("DRE_AGENT_KEY")
        .env_remove("DRE_AGENT_ENROL_TOKEN")
        .stderr(std::process::Stdio::inherit());
    let out = cmd
        .output()
        .map_err(|e| format!("could not start {}: {e}", bin.display()))?;
    Ok(read_validation(out.status, &out.stdout))
}

/// Map `dre/validate/v1`'s `errors` and `diagnostics` (`severity`, `code`, `message`, `file`;
/// `line` is dropped) to Cloud's list, capped.
fn read_validation(status: ExitStatus, stdout: &[u8]) -> Validation {
    let doc = serde_json::from_slice::<ValidateDoc>(stdout).ok();
    let errors = doc.as_ref().map_or(0, |d| d.errors);
    let document = doc.map(|d| {
        d.diagnostics
            .into_iter()
            .take(MAX_DIAGNOSTICS)
            .map(|d| Diagnostic {
                report: None,
                path: d.file,
                severity: d.severity,
                code: d.code,
                message: d.message.chars().take(MAX_MESSAGE).collect(),
            })
            .collect()
    });
    Validation {
        status,
        document,
        errors,
    }
}

#[derive(Deserialize)]
struct ValidateDoc {
    errors: u64,
    diagnostics: Vec<RawDiagnostic>,
}

#[derive(Deserialize)]
struct RawDiagnostic {
    severity: String,
    code: Option<String>,
    message: String,
    file: Option<String>,
}

/// The largest schedule document sent to Cloud, serialized.
pub const MAX_SCHEDULE: usize = 1024 * 1024;

/// What `dre schedule ls --output json` said.
pub struct Schedule {
    pub status: ExitStatus,
    /// `None` when `dre` exited non-zero or printed no JSON.
    pub document: Option<serde_json::Value>,
}

impl Schedule {
    /// Every occurrence's command: its `invocation.argv` without the leading `dre`.
    pub fn commands(&self) -> Vec<Vec<&str>> {
        let occurrences = self
            .document
            .as_ref()
            .and_then(|d| d["occurrences"].as_array());
        occurrences
            .into_iter()
            .flatten()
            .filter_map(|o| o["invocation"]["argv"].as_array())
            .map(|argv| argv.iter().skip(1).filter_map(|a| a.as_str()).collect())
            .collect()
    }
}

/// `dre schedule ls --output json [--split] [--from=..] [--to=..]` in `dir`. Stdout is the
/// document; stderr goes to the agent's stderr.
pub fn schedule_ls(
    bin: &Path,
    dir: &Path,
    from: Option<&str>,
    to: Option<&str>,
    split: bool,
) -> Result<Schedule, Error> {
    let mut cmd = Command::new(bin);
    cmd.current_dir(dir)
        .args(["schedule", "ls", "--output", "json"]);
    if split {
        cmd.arg("--split");
    }
    // `--from=x` keeps a value that starts with `-` from being read as a flag.
    if let Some(from) = from {
        cmd.arg(format!("--from={from}"));
    }
    if let Some(to) = to {
        cmd.arg(format!("--to={to}"));
    }
    cmd.env_remove("DRE_AGENT_KEY")
        .env_remove("DRE_AGENT_ENROL_TOKEN")
        .stderr(std::process::Stdio::inherit());
    let out = cmd
        .output()
        .map_err(|e| format!("could not start {}: {e}", bin.display()))?;
    let document = out
        .status
        .success()
        .then(|| serde_json::from_slice(&out.stdout).ok())
        .flatten();
    Ok(Schedule {
        status: out.status,
        document,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_are_capped_and_messages_truncated() {
        let one = format!(
            r#"{{"severity":"warning","code":"c","message":"{}","file":null,"line":3}}"#,
            "é".repeat(MAX_MESSAGE + 5)
        );
        let many = vec![one; MAX_DIAGNOSTICS + 1].join(",");
        let doc = format!(r#"{{"errors":0,"diagnostics":[{many}]}}"#);
        let status = Command::new("true").status().unwrap();
        let v = read_validation(status, doc.as_bytes());
        let list = v.document.unwrap();
        assert_eq!(list.len(), MAX_DIAGNOSTICS);
        assert_eq!(list[0].message.chars().count(), MAX_MESSAGE);
    }
}

/// `dre <args> --target-path target` in `dir`. Its console output goes to the agent's stderr.
pub fn run(bin: &Path, dir: &Path, args: &[String]) -> Result<Run, Error> {
    let mut cmd = Command::new(bin);
    cmd.current_dir(dir).args(args);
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
