mod common;

use std::time::Duration;

use common::{FakeCloud, fake_dre, job, project};
use dre_agent::{Cloud, Executor, serve_one};

fn executor() -> Executor {
    Executor::new(fake_dre())
}

fn cloud(fake: &FakeCloud) -> Cloud {
    Cloud::new(&fake.url, "key-abc").with_wait(Duration::from_secs(1))
}

#[test]
fn enrolling_sends_the_token_once_and_later_calls_use_the_agent_key() {
    let fake = FakeCloud::start();
    let key = Cloud::enrol(&fake.url, "enrol-123", "agent-a").unwrap();
    assert_eq!(key, "key-abc");

    let cloud = Cloud::new(&fake.url, &key).with_wait(Duration::from_secs(1));
    assert!(!serve_one(&cloud, &executor()).unwrap(), "no job queued");

    let seen = fake.seen();
    assert_eq!(seen[0].json()["token"], "enrol-123");
    assert_eq!(seen[1].method, "GET");
    assert_eq!(seen[1].url, "/agent/jobs?wait=1s");
    assert_eq!(seen[1].auth.as_deref(), Some("Bearer key-abc"));
    assert!(!String::from_utf8_lossy(&seen[1].body).contains("enrol-123"));
}

#[test]
fn a_bad_enrol_token_is_an_error() {
    let fake = FakeCloud::start();
    assert!(Cloud::enrol(&fake.url, "wrong", "agent-a").is_err());
}

#[test]
fn a_preview_runs_without_delivering_streams_its_outputs_and_keeps_nothing() {
    let fake = FakeCloud::start();
    let p = project();
    let log = p.dir.path().join("dre.log");
    fake.queue(job(
        "job_1",
        "preview",
        &p,
        &format!("log: {}\nmode: ok\n", log.display()),
    ));

    assert!(serve_one(&cloud(&fake), &executor()).unwrap());

    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.contains("args=run --select ar_aging_emea --no-deliver --target-path target"),
        "{log}"
    );
    let cwd = log.lines().find_map(|l| l.strip_prefix("cwd=")).unwrap();
    assert!(
        !std::path::Path::new(cwd).exists(),
        "checkout {cwd} is deleted"
    );

    let uploads = fake.posts_to("/agent/jobs/job_1/outputs");
    assert_eq!(uploads.len(), 1);
    assert!(uploads[0].chunked, "outputs stream as chunked bodies");
    assert_eq!(uploads[0].body, b"preview bytes");
    assert_eq!(
        uploads[0].url,
        "/agent/jobs/job_1/outputs?path=ar_aging_emea%2Fdefault%2Fruns%2Fr1%2Far_aging_emea.xlsx"
    );

    let result = fake.posts_to("/agent/jobs/job_1/result")[0].json();
    assert_eq!(result["outcome"], "succeeded");
    assert_eq!(result["rows"], 42);
    assert_eq!(result["bindings"][0]["duration_ms"], 1200);
    assert_eq!(
        result["outputs"][0]["name"],
        "ar_aging_emea/default/runs/r1/ar_aging_emea.xlsx"
    );
    assert_eq!(result["outputs"][0]["size"], 13);
}

#[test]
fn a_run_delivers_and_reports_metadata_only() {
    let fake = FakeCloud::start();
    let p = project();
    let log = p.dir.path().join("dre.log");
    fake.queue(job(
        "job_2",
        "run",
        &p,
        &format!("log: {}\nmode: ok\n", log.display()),
    ));

    assert!(serve_one(&cloud(&fake), &executor()).unwrap());

    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.contains("args=run --select ar_aging_emea --target-path target\n"),
        "{log}"
    );
    assert!(
        fake.posts_to("/outputs").is_empty(),
        "a run uploads no outputs"
    );
    let result = fake.posts_to("/agent/jobs/job_2/result")[0].json();
    assert_eq!(result["outcome"], "succeeded");
    assert_eq!(result["rows"], 42);
    assert_eq!(result["bindings"][0]["report"], "ar_aging_emea");
    assert!(result["started_at"].as_str().unwrap().ends_with('Z'));
    assert!(result["outputs"].as_array().unwrap().is_empty());
}

#[test]
fn a_preview_over_the_cap_sends_no_outputs_and_fails() {
    let fake = FakeCloud::start();
    let p = project();
    fake.queue(job("job_3", "preview", &p, "mode: big\n"));

    let mut ex = executor();
    ex.preview_cap = 1000;
    serve_one(&cloud(&fake), &ex).unwrap();

    assert!(fake.posts_to("/outputs").is_empty());
    let result = fake.posts_to("/agent/jobs/job_3/result")[0].json();
    assert_eq!(result["outcome"], "failed");
    assert!(
        result["error"].as_str().unwrap().contains("cap"),
        "{result}"
    );
}

#[test]
fn a_file_outside_the_checkout_is_refused_before_dre_runs() {
    let fake = FakeCloud::start();
    let p = project();
    let log = p.dir.path().join("dre.log");
    let mut j = job("job_4", "preview", &p, &format!("log: {}\n", log.display()));
    j["files"][0]["path"] = "../escape.yml".into();
    fake.queue(j);

    serve_one(&cloud(&fake), &executor()).unwrap();

    assert!(!log.exists(), "dre never ran");
    let result = fake.posts_to("/agent/jobs/job_4/result")[0].json();
    assert_eq!(result["outcome"], "failed");
    assert!(result["error"].as_str().unwrap().contains("../escape.yml"));
}

#[test]
fn a_file_in_the_git_folder_is_refused() {
    let fake = FakeCloud::start();
    let p = project();
    let mut j = job("job_6", "run", &p, "mode: ok\n");
    j["files"][0]["path"] = ".git/hooks/post-checkout".into();
    fake.queue(j);

    serve_one(&cloud(&fake), &executor()).unwrap();

    let result = fake.posts_to("/agent/jobs/job_6/result")[0].json();
    assert_eq!(result["outcome"], "failed");
    assert!(result["error"].as_str().unwrap().contains(".git/hooks"));
}

#[test]
fn a_dre_that_writes_no_results_fails_with_its_exit_code() {
    let fake = FakeCloud::start();
    let p = project();
    fake.queue(job("job_5", "run", &p, "mode: crash\n"));

    serve_one(&cloud(&fake), &executor()).unwrap();

    let result = fake.posts_to("/agent/jobs/job_5/result")[0].json();
    assert_eq!(result["outcome"], "failed");
    assert!(
        result["error"].as_str().unwrap().contains("exit status: 2"),
        "{result}"
    );
}
