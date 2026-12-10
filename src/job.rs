//! One job: check out the project at Cloud's commit, write the self-serve YAML into it, run
//! `dre`, stream a preview's outputs, and report metadata. The checkout is a temp dir, deleted
//! when the job ends, whatever happened.

use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::cloud::{Cloud, Error};
use crate::dre::{self, Binding};

/// The default time limits: a git fetch or checkout, and each `dre` invocation.
pub const GIT_TIMEOUT: Duration = Duration::from_secs(300);
pub const JOB_TIMEOUT: Duration = Duration::from_secs(3600);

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
    /// What `dre run --select` gets: the report's name. Absent for a validate.
    #[serde(default)]
    pub report: Option<String>,
    /// What a validate selects: one or more report names.
    #[serde(default)]
    pub reports: Vec<String>,
    /// A `scheduled` job's arguments to `dre` (after `dre` itself).
    #[serde(default)]
    pub command: Vec<String>,
    /// A `schedule_ls` window (RFC 3339), both optional.
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    /// The self-serve YAML, written into the checkout before `dre` runs.
    #[serde(default)]
    pub files: Vec<File>,
    /// A `run_outputs` job's run folders, each under the target path's `run/`.
    #[serde(default)]
    pub runs: Vec<String>,
    /// A `run_outputs` job's one file to stream; without it the folders' files are listed. A
    /// `reproduce` job's one file to stream, relative to the new run folder; without it, all.
    #[serde(default)]
    pub file: Option<String>,
    /// A `reproduce` job's Set, as the original run had it.
    #[serde(default)]
    pub set: Option<String>,
    /// A `run` or `preview` job's values for `var()`: `dre run --var=<name>=<value>` each.
    #[serde(default)]
    pub vars: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// `dre run --no-deliver`: render everything, deliver nothing, stream the outputs to Cloud.
    Preview,
    /// `dre run`: deliver from inside the network, report metadata only.
    Run,
    /// `dre validate --json --live`: check the reports' definitions, report diagnostics.
    Validate,
    /// `dre schedule ls --output json`: report the schedule document as is.
    ScheduleLs,
    /// Run a command Cloud names, but only one this commit's schedules list.
    Scheduled,
    /// List a past run's files from the kept run folders, or stream one of them.
    RunOutputs,
    /// `dre run --no-deliver` of a past run's report and Set, on today's data: stream its file
    /// to Cloud, deliver and keep nothing.
    Reproduce,
}

#[derive(Debug, Deserialize)]
pub struct File {
    /// Relative to the project root.
    pub path: String,
    pub content: String,
}

/// What the agent tells Cloud about a job: metadata, never rows.
#[derive(Debug, Default, Serialize)]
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
    /// A validate's diagnostics (absent for other kinds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validation: Option<Vec<dre::Diagnostic>>,
    /// A `schedule_ls`'s document, as `dre` printed it (absent for other kinds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub struct Output {
    pub name: String,
    pub size: u64,
}

pub struct Executor {
    pub dre_bin: PathBuf,
    pub preview_cap: u64,
    /// The longest each git step may take.
    pub git_timeout: Duration,
    /// The longest each `dre` invocation may take.
    pub job_timeout: Duration,
    /// The pause between tries at posting a result.
    pub retry_after: Duration,
    /// Where run folders are kept (dre's target path: `<it>/run/<report>/<set>/runs/<id>`), so
    /// Cloud can show past outputs. `None`: runs keep nothing and `run_outputs` jobs fail.
    pub target_path: Option<PathBuf>,
}

impl Executor {
    pub fn new(dre_bin: impl Into<PathBuf>) -> Self {
        Executor {
            dre_bin: dre_bin.into(),
            preview_cap: PREVIEW_CAP,
            git_timeout: GIT_TIMEOUT,
            job_timeout: JOB_TIMEOUT,
            retry_after: Duration::from_secs(5),
            target_path: None,
        }
    }

    /// Run the job and post its result. Errors only when Cloud can't be reached; a failing
    /// job is a `failed` result.
    pub fn execute(&self, job: &Job, cloud: &Cloud) -> Result<(), Error> {
        let started_at = humantime::format_rfc3339_seconds(SystemTime::now()).to_string();
        let clock = Instant::now();
        let mut result = self.attempt(job, cloud).unwrap_or_else(|e| JobResult {
            outcome: if e.is::<dre::TimedOut>() {
                "timed_out"
            } else {
                "failed"
            }
            .into(),
            error: Some(e.to_string()),
            ..JobResult::default()
        });
        result.started_at = started_at;
        result.duration_ms = clock.elapsed().as_millis() as u64;
        self.post(&job.id, &result, cloud)
    }

    /// Post a failed result for a job the agent could not read, so Cloud isn't left waiting.
    pub fn refuse(&self, id: &str, why: &str, cloud: &Cloud) -> Result<(), Error> {
        let result = JobResult {
            outcome: "failed".into(),
            started_at: humantime::format_rfc3339_seconds(SystemTime::now()).to_string(),
            error: Some(format!("refused job {id}: {why}")),
            ..JobResult::default()
        };
        self.post(id, &result, cloud)
    }

    /// The ledger needs every result: retry a few times before giving the job up.
    fn post(&self, id: &str, result: &JobResult, cloud: &Cloud) -> Result<(), Error> {
        let mut tries = 0;
        loop {
            match cloud.post_result(id, result) {
                Err(e) if tries < 3 => {
                    tries += 1;
                    eprintln!("dre-agent: posting job {id}'s result: {e}; retrying");
                    std::thread::sleep(self.retry_after);
                }
                done => return done,
            }
        }
    }

    fn attempt(&self, job: &Job, cloud: &Cloud) -> Result<JobResult, Error> {
        if job.kind == Kind::RunOutputs {
            return self.run_outputs(job, cloud);
        }
        let names: Vec<&String> = match job.kind {
            Kind::Validate if job.reports.is_empty() || job.report.is_some() => {
                let e = format!(
                    "refused job {}: a validate has reports and no report",
                    job.id
                );
                return Err(e.into());
            }
            Kind::Validate => job.reports.iter().collect(),
            Kind::ScheduleLs | Kind::Scheduled | Kind::RunOutputs => Vec::new(),
            Kind::Preview | Kind::Run | Kind::Reproduce => {
                job.report.iter().chain(&job.set).collect()
            }
        };
        if job.report.is_none() && matches!(job.kind, Kind::Preview | Kind::Run | Kind::Reproduce) {
            return Err(format!("refused job {}: no report", job.id).into());
        }
        if let Some(bad) = names.iter().find(|r| r.starts_with('-')) {
            return Err(format!("refused job {}: bad report {bad}", job.id).into());
        }
        if let Some(bad) = job.vars.keys().find(|k| k.is_empty() || k.contains('=')) {
            return Err(format!("refused job {}: bad var {bad}", job.id).into());
        }
        // A scheduled command must come from the analysts' own commit: files could add a schedule.
        if job.kind == Kind::Scheduled && !job.files.is_empty() {
            return Err(format!("refused job {}: a scheduled job carries no files", job.id).into());
        }
        let checkout = tempfile::Builder::new().prefix("dre-agent-").tempdir()?;
        let dir = &checkout.path().canonicalize()?;
        fetch(dir, &job.repo_url, &job.commit, self.git_timeout)?;
        // Only this run's results count, not any committed with the project.
        let _ = std::fs::remove_dir_all(dir.join(dre::TARGET));
        for f in &job.files {
            let refused = || format!("refused file {}: not inside the project", f.path);
            let rel = Path::new(&f.path);
            let parent = rel.parent().ok_or_else(refused)?;
            if !plain(rel) || rel.starts_with(".git") {
                return Err(refused().into());
            }
            std::fs::create_dir_all(dir.join(parent))?;
            // A symlinked folder in the project must not lead outside it.
            if !dir.join(parent).canonicalize()?.starts_with(dir) || dir.join(rel).is_symlink() {
                return Err(refused().into());
            }
            std::fs::write(dir.join(rel), &f.content)?;
        }

        if job.kind == Kind::Validate {
            let v = dre::validate(&self.dre_bin, dir, &job.reports, self.job_timeout)?;
            return Ok(JobResult {
                outcome: v.outcome().into(),
                error: v.error(),
                validation: Some(v.document.unwrap_or_default()),
                ..JobResult::default()
            });
        }
        if job.kind == Kind::ScheduleLs {
            return self.schedule_ls(job, dir);
        }
        let args: Vec<String> = match job.kind {
            Kind::Scheduled => {
                self.check_scheduled(job, dir)?;
                job.command.clone()
            }
            _ => {
                let report = job.report.clone().unwrap_or_default();
                let mut a: Vec<String> = ["run", "--select", &report].map(Into::into).into();
                if let (Some(set), Kind::Reproduce) = (&job.set, job.kind) {
                    a.extend(["--set".into(), set.clone()]);
                }
                if matches!(job.kind, Kind::Preview | Kind::Run) {
                    a.extend(job.vars.iter().map(|(k, v)| format!("--var={k}={v}")));
                }
                if matches!(job.kind, Kind::Preview | Kind::Reproduce) {
                    a.push("--no-deliver".into());
                }
                a
            }
        };
        let run = dre::run(&self.dre_bin, dir, &args, self.job_timeout)?;
        if let (Some(keep), Kind::Run | Kind::Scheduled) = (&self.target_path, job.kind) {
            for b in &run.bindings {
                let Some(run) = b.run.as_deref() else {
                    continue;
                };
                // The run is delivered already: keeping its folder failing mustn't fail it.
                if let Err(e) =
                    keep_run(&dir.join(dre::TARGET).join("run"), keep, run, &b.delivered)
                {
                    eprintln!("dre-agent: keeping run folder {run}: {e}");
                }
            }
        }
        let mut result = JobResult {
            outcome: run.outcome(),
            rows: run.bindings.iter().map(|b| b.rows).sum(),
            error: run.error(),
            bindings: run.bindings,
            ..JobResult::default()
        };
        if matches!(job.kind, Kind::Preview | Kind::Reproduce) {
            let mut files = Vec::new();
            for f in &run.files {
                // dre 0.14 writes the path relative to the target path; its docs say relative
                // to the project root. Take either.
                let target = dir.join(dre::TARGET);
                let base = if dir.join(f).exists() {
                    dir
                } else {
                    target.as_path()
                };
                let path = base.join(f).canonicalize()?;
                if !plain(f) || !path.starts_with(dir) {
                    let e = format!("refused output {}: outside the checkout", f.display());
                    return Err(e.into());
                }
                // The name Cloud shows: the path under target/run, so names don't collide.
                let name = path
                    .strip_prefix(target.join("run").canonicalize().unwrap_or_default())
                    .unwrap_or(f);
                let name = name.to_string_lossy().replace('\\', "/");
                // `<report>/<set>/runs/<run id>/<file>`: a re-produce wants only its one file.
                let rel: Vec<&str> = name.splitn(5, '/').collect();
                if job.kind == Kind::Reproduce
                    && job.file.as_deref().is_some_and(|f| rel.get(4) != Some(&f))
                {
                    continue;
                }
                files.push((name, path.metadata()?.len(), path));
            }
            if let (Some(file), true) = (&job.file, files.is_empty() && job.kind == Kind::Reproduce)
            {
                result.outcome = "failed".into();
                result.error = Some(format!("the report no longer makes {file}"));
                return Ok(result);
            }
            let total: u64 = files.iter().map(|f| f.1).sum();
            if total > self.preview_cap {
                result.outcome = "failed".into();
                result.error = Some(format!(
                    "preview outputs are {total} bytes, over the {} byte transit cap",
                    self.preview_cap
                ));
                return Ok(result);
            }
            for (name, size, path) in files {
                cloud.upload_output(&job.id, &name, std::fs::File::open(path)?)?;
                result.outputs.push(Output { name, size });
            }
        }
        Ok(result)
    }
}

impl Executor {
    /// List the files of `job.runs` (under the target path's `run/`), or stream `job.file`.
    /// `gone` when a folder or the file isn't there any more.
    fn run_outputs(&self, job: &Job, cloud: &Cloud) -> Result<JobResult, Error> {
        let keep = self.target_path.as_ref().ok_or(
            "this agent keeps no run folders: set DRE_AGENT_TARGET_PATH to the target path its runs use",
        )?;
        let root = keep.join("run");
        let gone = |why: &str| JobResult {
            outcome: "gone".into(),
            error: Some(why.into()),
            ..JobResult::default()
        };
        if let Some(bad) = job.runs.iter().find(|r| !plain(Path::new(r))) {
            return Err(format!("refused run folder {bad}").into());
        }
        let Ok(root) = root.canonicalize() else {
            return Ok(gone("no run folders are kept here"));
        };
        let mut result = JobResult {
            outcome: "succeeded".into(),
            ..JobResult::default()
        };
        if let Some(file) = &job.file {
            let rel = Path::new(file);
            let ours = job
                .runs
                .iter()
                .any(|r| rel.starts_with(r) && rel != Path::new(r));
            if !plain(rel) || !ours {
                return Err(format!("refused file {file}: not in this run's folders").into());
            }
            let path = match root.join(rel).canonicalize() {
                Ok(path) if !path.starts_with(&root) || !path.is_file() => {
                    return Err(format!("refused file {file}: not in this run's folders").into());
                }
                Ok(path) => path,
                Err(_) => match still_delivered(keep, &job.runs)
                    .into_iter()
                    .find(|d| &d.name == file)
                {
                    Some(d) => d.location,
                    None => {
                        return Ok(gone(
                            "this file is no longer in its run folder or at its destination",
                        ));
                    }
                },
            };
            let size = path.metadata()?.len();
            if size > self.preview_cap {
                let cap = self.preview_cap;
                return Err(
                    format!("{file} is {size} bytes, over the {cap} byte transit cap").into(),
                );
            }
            cloud.upload_output(&job.id, file, std::fs::File::open(&path)?)?;
            result.outputs.push(Output {
                name: file.clone(),
                size,
            });
            return Ok(result);
        }
        let mut found = Vec::new();
        for r in &job.runs {
            let dir = root.join(r);
            if dir.is_dir() {
                list_files(&dir, &mut found)?;
            }
        }
        let pruned: Vec<&String> = job.runs.iter().filter(|r| !root.join(r).is_dir()).collect();
        let from_destination: Vec<Output> = still_delivered(keep, &job.runs)
            .into_iter()
            .filter(|d| pruned.iter().any(|r| d.name.starts_with(&format!("{r}/"))))
            .map(|d| Output {
                name: d.name,
                size: d.size,
            })
            .collect();
        if found.is_empty() && from_destination.is_empty() {
            return Ok(gone(
                "this run's folder is no longer kept, and its files can't be read back from where they were delivered",
            ));
        }
        result.outputs = from_destination;
        found.sort();
        for path in found {
            // Not outputs: dre's own record of the run.
            if matches!(
                path.file_name().and_then(|n| n.to_str()),
                Some("run_results.json" | "dre.log" | "held.json")
            ) {
                continue;
            }
            let name = path.strip_prefix(&root).unwrap_or(&path);
            result.outputs.push(Output {
                name: name.to_string_lossy().replace('\\', "/"),
                size: path.metadata()?.len(),
            });
        }
        result.outputs.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(result)
    }

    fn schedule_ls(&self, job: &Job, dir: &Path) -> Result<JobResult, Error> {
        let ls = dre::schedule_ls(
            &self.dre_bin,
            dir,
            job.from.as_deref(),
            job.to.as_deref(),
            false,
            self.job_timeout,
        )?;
        let Some(document) = ls.document else {
            return Err(format!("dre schedule ls {}", ls.status).into());
        };
        let size = document.to_string().len();
        if size > dre::MAX_SCHEDULE {
            return Err(format!("the schedule document is {size} bytes, over the 1 MB cap").into());
        }
        Ok(JobResult {
            outcome: "succeeded".into(),
            schedule: Some(document),
            ..JobResult::default()
        })
    }

    /// Refuse a command no occurrence of this commit's schedules (now -1 day to +1 day, whole
    /// or split into one per report and Set) lists: Cloud can't make the agent run any other
    /// `dre` arguments.
    fn check_scheduled(&self, job: &Job, dir: &Path) -> Result<(), Error> {
        let day = Duration::from_secs(86_400);
        let now = SystemTime::now();
        let stamp = |t| humantime::format_rfc3339_seconds(t).to_string();
        let (from, to) = (stamp(now - day), stamp(now + day));
        for split in [false, true] {
            let ls = dre::schedule_ls(
                &self.dre_bin,
                dir,
                Some(&from),
                Some(&to),
                split,
                self.job_timeout,
            )?;
            if ls.document.is_none() {
                return Err(format!("dre schedule ls {}", ls.status).into());
            }
            if ls.commands().iter().any(|c| c == &job.command) {
                return Ok(());
            }
        }
        Err("command not in this commit's schedules".into())
    }
}

/// Every regular file under `dir`, through no symlink.
fn list_files(dir: &Path, found: &mut Vec<PathBuf>) -> Result<(), Error> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let t = e.file_type()?;
        if t.is_dir() {
            list_files(&e.path(), found)?;
        } else if t.is_file() {
            found.push(e.path());
        }
    }
    Ok(())
}

/// Where the agent notes a run's files that went to a local path: beside the run folders, so it
/// outlives a pruned one.
fn delivered_index(keep: &Path, run: &str) -> PathBuf {
    keep.join("delivered").join(format!("{run}.json"))
}

/// The files of `runs` still at the local path they were delivered to, unchanged in size.
fn still_delivered(keep: &Path, runs: &[String]) -> Vec<dre::Delivered> {
    let read = |run: &String| -> Vec<dre::Delivered> {
        std::fs::read(delivered_index(keep, run))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    };
    runs.iter()
        .flat_map(|r| {
            read(r)
                .into_iter()
                .filter(move |d| d.name.starts_with(&format!("{r}/")))
        })
        .filter(|d| {
            d.location.is_absolute()
                && std::fs::symlink_metadata(&d.location)
                    .is_ok_and(|m| m.is_file() && m.len() == d.size)
        })
        .collect()
}

/// Copy run folder `run` from the checkout's `from` to the kept `keep/run`, name it `current` in
/// its Binding's folder, as dre does, and note where its files were delivered locally.
fn keep_run(
    from: &Path,
    keep: &Path,
    run: &str,
    delivered: &[dre::Delivered],
) -> Result<(), Error> {
    fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            let t = e.file_type()?;
            if t.is_dir() {
                copy(&e.path(), &to.join(e.file_name()))?;
            } else if t.is_file() {
                std::fs::copy(e.path(), to.join(e.file_name()))?;
            }
        }
        Ok(())
    }
    let rel = Path::new(run);
    if !plain(rel) {
        return Err(format!("refused run folder {run}").into());
    }
    let to = keep.join("run");
    copy(&from.join(rel), &to.join(rel))?;
    if !delivered.is_empty() {
        let index = delivered_index(keep, run);
        std::fs::create_dir_all(index.parent().expect("a run folder has a parent"))?;
        std::fs::write(index, serde_json::to_vec(delivered)?)?;
    }
    if let (Some(binding), Some(id)) = (rel.parent().and_then(Path::parent), rel.file_name()) {
        std::fs::write(to.join(binding).join("current"), id.as_encoded_bytes())?;
    }
    Ok(())
}

/// Relative, with no `..`, `.` or root.
fn plain(path: &Path) -> bool {
    path.components().all(|c| matches!(c, Component::Normal(_)))
}

/// Fetch just `commit` into an empty `dir`, with whatever git credentials the agent has.
fn fetch(dir: &Path, url: &str, commit: &str, timeout: Duration) -> Result<(), Error> {
    let steps: [&[&str]; 3] = [
        &["init", "--quiet"],
        &["fetch", "--quiet", "--depth", "1", "--", url, commit],
        &["checkout", "--quiet", "--detach", "FETCH_HEAD"],
    ];
    for args in steps {
        let mut git = Command::new("git");
        git.args(args).current_dir(dir);
        for k in dre::AGENT_SECRETS {
            git.env_remove(k);
        }
        git.stdout(Stdio::piped()).stderr(Stdio::piped());
        let out = dre::wait(&mut git, "git", timeout)?;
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
