//! `dre-agent`: runs DRE Cloud jobs inside the customer's network by calling the `dre` CLI.
//! It pulls work over HTTPS (docs/protocol.md), keeps every credential in its own environment,
//! and sends Cloud metadata plus, for previews only, the rendered outputs.

mod cloud;
mod dre;
mod job;

pub use cloud::{Cloud, Error};
pub use job::{Executor, Job, JobResult, Kind, PREVIEW_CAP};

/// Wait for one job and run it. `Ok(false)` when Cloud had none within the wait.
pub fn serve_one(cloud: &Cloud, executor: &Executor) -> Result<bool, Error> {
    let Some(job) = cloud.next_job()? else {
        return Ok(false);
    };
    eprintln!("dre-agent: job {} ({:?})", job.id, job.kind);
    executor.execute(&job, cloud)?;
    Ok(true)
}

/// Run every job Cloud has, then stop: `Ok(n)` once Cloud answers 204 (`n` jobs ran). For a
/// For a scheduler that runs the agent on a timer instead of keeping it alive (`--once`).
pub fn serve_once(cloud: &Cloud, executor: &Executor) -> Result<usize, Error> {
    let mut ran = 0;
    while serve_one(cloud, executor)? {
        ran += 1;
    }
    Ok(ran)
}
