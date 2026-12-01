//! Running the `dre` CLI and reading what it did from its `run_results.json` files.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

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
    /// Its run folder under the target path's `run/` (`<report>/<set>/runs/<run id>`).
    pub run: Option<String>,
    /// Its files that went to a local path, so they can be read back once the run folder is
    /// pruned. Never sent to Cloud.
    #[serde(skip)]
    pub delivered: Vec<Delivered>,
}

/// One output file that a local destination wrote to disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Delivered {
    /// Its name as Cloud knows it: `<run folder>/<file>`.
    pub name: String,
    pub size: u64,
    /// The absolute path it was delivered to.
    pub location: PathBuf,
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
    /// The report a live check failed for; null for `dre`'s static diagnostics, which don't
    /// name one.
    pub report: Option<String>,
    pub path: Option<String>,
    pub severity: String,
    pub code: Option<String>,
    pub message: String,
}

/// The most diagnostics a validate sends Cloud.
pub const MAX_DIAGNOSTICS: usize = 500;
/// The most characters of each diagnostic field (`message`, `code`, `path`) sent to Cloud.
pub const MAX_MESSAGE: usize = 2000;

/// The agent's own secrets, kept out of `dre`'s and `git`'s environment.
pub const AGENT_SECRETS: [&str; 3] = [
    "DRE_AGENT_KEY",
    "DRE_AGENT_ENROL_TOKEN",
    "DRE_AGENT_KEY_FILE",
];

/// `bin` in `dir` without the agent's own secrets or the git credentials it fetches with
/// (`GIT_CONFIG*`): a job's YAML can't read them with env_var().
fn command(bin: &Path, dir: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.current_dir(dir);
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(|k| k.starts_with("GIT_CONFIG")) {
            cmd.env_remove(k);
        }
    }
    for k in AGENT_SECRETS {
        cmd.env_remove(k);
    }
    cmd
}

/// A child that outlived its time limit and was killed, with its whole process group.
#[derive(Debug)]
pub struct TimedOut {
    pub what: &'static str,
    pub limit: Duration,
}

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} timed out after {} s",
            self.what,
            self.limit.as_secs()
        )
    }
}

impl std::error::Error for TimedOut {}

/// Run `cmd` to its end, or kill it and everything it started once `limit` has passed
/// (`TimedOut`). The caller sets stdout and stderr: a piped stdout is returned in the output.
pub fn wait(cmd: &mut Command, what: &'static str, limit: Duration) -> Result<Output, Error> {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd, 0);
    let child = cmd.spawn().map_err(|e| {
        format!(
            "could not start {}: {e}",
            cmd.get_program().to_string_lossy()
        )
    })?;
    let (done, finished) = mpsc::channel::<()>();
    let pid = child.id();
    // The watchdog kills the group on the deadline; it's told to stand down when the child ends.
    let watchdog = std::thread::spawn(move || {
        finished.recv_timeout(limit).is_err() && {
            kill_group(pid);
            true
        }
    });
    let out = Child::wait_with_output(child);
    let _ = done.send(());
    if watchdog.join().unwrap_or(false) {
        return Err(TimedOut { what, limit }.into());
    }
    Ok(out?)
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .status();
}

#[cfg(not(unix))]
fn kill_group(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .status();
}

fn cut(s: String) -> String {
    s.chars().take(MAX_MESSAGE).collect()
}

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

/// `dre validate --json --live --log-format json --select <report>...` in `dir`. Stdout is the
/// JSON document, then the live check's events, one per line; stderr goes to the agent's stderr.
pub fn validate(
    bin: &Path,
    dir: &Path,
    reports: &[String],
    timeout: Duration,
) -> Result<Validation, Error> {
    let mut cmd = command(bin, dir);
    // The document holds the static checks only; the live check's results are its events.
    cmd.args(["validate", "--json", "--live", "--log-format", "json"]);
    for r in reports {
        cmd.args(["--select", r]);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::inherit());
    let out = wait(&mut cmd, "dre", timeout)?;
    Ok(read_validation(out.status, &out.stdout))
}

/// Map `dre/validate/v1`'s `errors` and `diagnostics` (`severity`, `code`, `message`, `file`;
/// `line` is dropped) and each failed binding of the live check (a `binding_end` event, with
/// its report) to Cloud's list, capped.
fn read_validation(status: ExitStatus, stdout: &[u8]) -> Validation {
    // Events (a plugin install, say) can come before the document as well as after it.
    let values: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(stdout)
        .into_iter()
        .map_while(Result::ok)
        .collect();
    let doc = values
        .iter()
        .find(|v| v.get("event").is_none())
        .and_then(|v| serde_json::from_value::<ValidateDoc>(v.clone()).ok());
    let live: Vec<Diagnostic> = values
        .into_iter()
        .filter_map(|v| serde_json::from_value::<BindingEnd>(v).ok())
        .filter(|e| {
            e.event == "binding_end"
                && matches!(e.status.as_str(), "failed" | "cancelled" | "timed_out")
        })
        .map(|e| Diagnostic {
            message: cut(match &e.set {
                Some(set) => format!("set {set}: {}", e.error.unwrap_or(e.status)),
                None => e.error.unwrap_or(e.status),
            }),
            report: Some(cut(e.report)),
            path: None,
            severity: "error".into(),
            code: e.error_code.map(cut),
        })
        .collect();
    let errors = doc.as_ref().map_or(0, |d| d.errors) + live.len() as u64;
    let document = doc.map(|d| {
        d.diagnostics
            .into_iter()
            .map(|d| Diagnostic {
                report: None,
                path: d.file.map(cut),
                severity: if d.severity == "warning" {
                    "warning"
                } else {
                    "error"
                }
                .into(),
                code: d.code.map(cut),
                message: cut(d.message),
            })
            .chain(live)
            .take(MAX_DIAGNOSTICS)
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

/// A `dre/events/v1` event; only `binding_end` is read.
#[derive(Deserialize)]
struct BindingEnd {
    event: String,
    #[serde(default)]
    report: String,
    #[serde(default)]
    set: Option<String>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_code: Option<String>,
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
            // An argv with a non-string entry matches no command.
            .filter_map(|argv| argv.iter().skip(1).map(|a| a.as_str()).collect())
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
    timeout: Duration,
) -> Result<Schedule, Error> {
    let mut cmd = command(bin, dir);
    cmd.args(["schedule", "ls", "--output", "json"]);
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
    cmd.stdout(Stdio::piped()).stderr(Stdio::inherit());
    let out = wait(&mut cmd, "dre", timeout)?;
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

/// `dre <args> --target-path target` in `dir`. Its console output goes to the agent's stderr.
pub fn run(bin: &Path, dir: &Path, args: &[String], timeout: Duration) -> Result<Run, Error> {
    let mut cmd = command(bin, dir);
    cmd.args(args);
    cmd.args(["--target-path", TARGET])
        .stdout(std::io::stderr())
        .stderr(Stdio::inherit());
    let status = wait(&mut cmd, "dre", timeout)?.status;

    let mut found = Vec::new();
    find_results(&dir.join(TARGET).join("run"), &mut found);
    found.sort();
    let mut run = Run {
        status,
        bindings: Vec::new(),
        files: Vec::new(),
    };
    let runs = dir.join(TARGET).join("run");
    for path in found {
        let r: RunResults = serde_json::from_slice(&std::fs::read(&path)?)?;
        let folder = path.parent().and_then(|p| p.strip_prefix(&runs).ok());
        let folder = folder.map(|f| f.to_string_lossy().replace('\\', "/"));
        let delivered = folder
            .as_deref()
            .map(|f| local_deliveries(f, &r.outputs))
            .unwrap_or_default();
        run.bindings.push(Binding {
            report: r.report,
            set: r.set,
            status: r.status,
            started_at: r.started_at,
            duration_ms: r.duration_ms,
            rows: r.result_sets.iter().map(|s| s.rows).sum(),
            error: r.error,
            error_code: r.error_code,
            run: folder,
            delivered,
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
    #[serde(default)]
    size: u64,
    #[serde(default)]
    delivered_to: Option<String>,
}

/// The outputs of run folder `folder` delivered to an absolute local path (the `local`
/// destination). Other destinations (a bucket, a chat) can't be read back with what the agent
/// has, so they aren't listed.
fn local_deliveries(folder: &str, outputs: &[RunOutput]) -> Vec<Delivered> {
    outputs
        .iter()
        .filter_map(|o| {
            let location = PathBuf::from(o.delivered_to.as_deref()?);
            let path = o.path.to_string_lossy().replace('\\', "/");
            let (_, rest) = path.split_once(&format!("{folder}/"))?;
            location.is_absolute().then(|| Delivered {
                name: format!("{folder}/{rest}"),
                size: o.size,
                location,
            })
        })
        .collect()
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

    #[test]
    fn severities_are_error_or_warning_and_every_field_is_capped() {
        let long = "x".repeat(MAX_MESSAGE + 5);
        let doc = format!(
            r#"{{"errors":1,"diagnostics":[{{"severity":"fatal","code":"{long}","message":"m","file":"{long}"}}]}}"#
        );
        let status = Command::new("false").status().unwrap();
        let d = &read_validation(status, doc.as_bytes()).document.unwrap()[0];
        assert_eq!(d.severity, "error");
        assert_eq!(d.code.as_ref().unwrap().len(), MAX_MESSAGE);
        assert_eq!(d.path.as_ref().unwrap().len(), MAX_MESSAGE);
    }

    #[test]
    fn an_argv_with_a_non_string_entry_matches_no_command() {
        let status = Command::new("true").status().unwrap();
        let document = serde_json::json!({"occurrences": [
            {"invocation": {"argv": ["dre", "build", 1, "x"]}},
            {"invocation": {"argv": ["dre", "build", "y"]}},
        ]});
        let s = Schedule {
            status,
            document: Some(document),
        };
        assert_eq!(s.commands(), vec![vec!["build", "y"]]);
    }
}
