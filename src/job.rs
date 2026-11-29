//! One job: check out the project at Cloud's commit, write the self-serve YAML into it, run
//! `dre`, stream a preview's outputs, and report metadata. The checkout is a temp dir, deleted
//! when the job ends, whatever happened.

use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::cloud::{Cloud, Error};
use crate::dre::{self, Binding};

/// The default preview transit cap: 50 MB of outputs per preview.
pub const PREVIEW_CAP: u64 = 50 * 1024 * 1024;

#[derive(Debug, Deserialize)]
pub struct Job {
    pub id: String,
    pub kind: Kind,
    /// Where the analyst project lives; the agent fetches it with its own git credentials.
    pub repo_url: String,
    /// The commit Cloud pinned for this job (the head of the workspace's branch).
    pub commit: String,
    /// What `dre run --select` gets: the report's name.
    pub report: String,
    /// The self-serve YAML, written into the checkout before `dre` runs.
    #[serde(default)]
    pub files: Vec<File>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// `dre run --no-deliver`: render everything, deliver nothing, stream the outputs to Cloud.
    Preview,
    /// `dre run`: deliver from inside the network, report metadata only.
    Run,
}

#[derive(Debug, Deserialize)]
pub struct File {
    /// Relative to the project root.
    pub path: String,
    pub content: String,
}

/// What the agent tells Cloud about a job: metadata, never rows.
#[derive(Debug, Serialize)]
pub struct JobResult {
    pub outcome: String,
    pub started_at: String,
    pub duration_ms: u64,
    /// Rows over every query of every Binding.
    pub rows: u64,
    pub error: Option<String>,
    pub bindings: Vec<Binding>,
    /// The preview outputs streamed to Cloud (none for a run).
    pub outputs: Vec<Output>,
}

#[derive(Debug, Serialize)]
pub struct Output {
    pub name: String,
    pub size: u64,
}

pub struct Executor {
    pub dre_bin: PathBuf,
    pub preview_cap: u64,
}

impl Executor {
    pub fn new(dre_bin: impl Into<PathBuf>) -> Self {
        Executor {
            dre_bin: dre_bin.into(),
            preview_cap: PREVIEW_CAP,
        }
    }

    /// Run the job and post its result. Errors only when Cloud can't be reached; a failing
    /// job is a `failed` result.
    pub fn execute(&self, job: &Job, cloud: &Cloud) -> Result<(), Error> {
        let started_at = humantime::format_rfc3339_seconds(SystemTime::now()).to_string();
        let clock = Instant::now();
        let mut result = match self.attempt(job, cloud) {
            Ok(r) => r,
            Err(e) => JobResult {
                outcome: "failed".into(),
                started_at: String::new(),
                duration_ms: 0,
                rows: 0,
                error: Some(e.to_string()),
                bindings: Vec::new(),
                outputs: Vec::new(),
            },
        };
        result.started_at = started_at;
        result.duration_ms = clock.elapsed().as_millis() as u64;
        cloud.post_result(&job.id, &result)
    }

    fn attempt(&self, job: &Job, cloud: &Cloud) -> Result<JobResult, Error> {
        if job.report.starts_with('-') || job.repo_url.starts_with('-') {
            return Err(format!("refused job {}: bad report or repo_url", job.id).into());
        }
        let checkout = tempfile::Builder::new().prefix("dre-agent-").tempdir()?;
        let dir = checkout.path();
        fetch(dir, &job.repo_url, &job.commit)?;
        for f in &job.files {
            let rel = Path::new(&f.path);
            if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
                return Err(format!("refused file {}: not inside the project", f.path).into());
            }
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().expect("a file path has a parent"))?;
            std::fs::write(path, &f.content)?;
        }

        let run = dre::run(&self.dre_bin, dir, &job.report, job.kind == Kind::Preview)?;
        let mut result = JobResult {
            outcome: run.outcome(),
            started_at: String::new(),
            duration_ms: 0,
            rows: run.bindings.iter().map(|b| b.rows).sum(),
            error: run.error(),
            bindings: run.bindings,
            outputs: Vec::new(),
        };
        if job.kind == Kind::Preview {
            let total: u64 = run.files.iter().map(|f| f.size).sum();
            if total > self.preview_cap {
                result.outcome = "failed".into();
                result.error = Some(format!(
                    "preview outputs are {total} bytes, over the {} byte transit cap",
                    self.preview_cap
                ));
                return Ok(result);
            }
            for f in &run.files {
                if !f
                    .path
                    .components()
                    .all(|c| matches!(c, Component::Normal(_)))
                {
                    return Err(format!(
                        "refused output {}: outside the checkout",
                        f.path.display()
                    )
                    .into());
                }
                let name = f
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                cloud.upload_output(&job.id, &name, std::fs::File::open(dir.join(&f.path))?)?;
                result.outputs.push(Output { name, size: f.size });
            }
        }
        Ok(result)
    }
}

/// Fetch just `commit` into an empty `dir`, with whatever git credentials the agent has.
fn fetch(dir: &Path, url: &str, commit: &str) -> Result<(), Error> {
    let steps: [&[&str]; 3] = [
        &["init", "--quiet"],
        &["fetch", "--quiet", "--depth", "1", "--", url, commit],
        &["checkout", "--quiet", "--detach", "FETCH_HEAD"],
    ];
    for args in steps {
        let out = Command::new("git").args(args).current_dir(dir).output()?;
        if !out.status.success() {
            return Err(format!(
                "git {} failed: {}",
                args[0],
                String::from_utf8_lossy(&out.stderr).trim()
            )
            .into());
        }
    }
    Ok(())
}
