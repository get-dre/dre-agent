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
fn a_run_passes_its_vars_to_dre_and_refuses_a_bad_name() {
    let fake = FakeCloud::start();
    let p = project();
    let log = p.dir.path().join("dre.log");
    let mut j = job(
        "job_v",
        "run",
        &p,
        &format!("log: {}\nmode: ok\n", log.display()),
    );
    j["vars"] = serde_json::json!({"as_of": "2026-10-31", "region": "EMEA"});
    fake.queue(j);
    let mut bad = job("job_b", "run", &p, "mode: ok\n");
    bad["vars"] = serde_json::json!({"a=b": "1"});
    fake.queue(bad);

    assert!(serve_one(&cloud(&fake), &executor()).unwrap());
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.contains(
            "args=run --select ar_aging_emea --var=as_of=2026-10-31 --var=region=EMEA --target-path target\n"
        ),
        "{log}"
    );

    assert!(serve_one(&cloud(&fake), &executor()).unwrap());
    let result = fake.posts_to("/agent/jobs/job_b/result")[0].json();
    assert_eq!(result["outcome"], "failed");
    assert!(
        result["error"].as_str().unwrap().contains("bad var"),
        "{result}"
    );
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

fn validate_job(id: &str, p: &common::Project, yaml: &str, reports: &[&str]) -> serde_json::Value {
    let mut j = job(id, "validate", p, yaml);
    j.as_object_mut().unwrap().remove("report");
    j["reports"] = serde_json::json!(reports);
    j
}

#[test]
fn a_validate_checks_each_report_live_and_reports_diagnostics_only() {
    let fake = FakeCloud::start();
    let p = project();
    let log = p.dir.path().join("dre.log");
    let yaml = format!("log: {}\nmode: invalid\n", log.display());
    fake.queue(validate_job("job_v1", &p, &yaml, &["a", "b"]));

    assert!(serve_one(&cloud(&fake), &executor()).unwrap());

    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.contains("args=validate --json --live --log-format json --select a --select b\n"),
        "{log}"
    );
    let result = fake.posts_to("/agent/jobs/job_v1/result")[0].json();
    assert_eq!(result["outcome"], "failed");
    assert_eq!(result["validation"].as_array().unwrap().len(), 2);
    assert_eq!(
        result["validation"][0],
        serde_json::json!({"report": null, "path": "reports/ar.yml", "severity": "error",
            "code": "unknown-column", "message": "no column amount"})
    );
    assert_eq!(result["validation"][1]["severity"], "warning");
    assert_eq!(result["validation"][1]["path"], serde_json::Value::Null);
    assert!(result["bindings"].as_array().unwrap().is_empty());
    assert!(result["outputs"].as_array().unwrap().is_empty());
    assert!(!result.to_string().contains("secret row"));
}

#[test]
fn a_live_failure_is_reported_against_its_report() {
    let fake = FakeCloud::start();
    let p = project();
    fake.queue(validate_job("job_v7", &p, "mode: live_fail\n", &["a", "b"]));
    serve_one(&cloud(&fake), &executor()).unwrap();
    let result = fake.posts_to("/agent/jobs/job_v7/result")[0].json();
    assert_eq!(result["outcome"], "failed");
    assert_eq!(
        result["validation"],
        serde_json::json!([{"report": "a", "path": null, "severity": "error", "code": "query-failed",
            "message": "set north: query `sales` doesn't return `category`"}])
    );
}

#[test]
fn a_clean_validate_succeeds_with_an_empty_list() {
    let fake = FakeCloud::start();
    let p = project();
    fake.queue(validate_job("job_v2", &p, "mode: ok\n", &["a"]));
    serve_one(&cloud(&fake), &executor()).unwrap();
    let result = fake.posts_to("/agent/jobs/job_v2/result")[0].json();
    assert_eq!(result["outcome"], "succeeded");
    assert_eq!(result["validation"], serde_json::json!([]));
}

#[test]
fn a_validate_with_no_reports_or_a_dash_report_is_refused() {
    for (id, reports) in [("job_v3", vec![]), ("job_v4", vec!["a", "--live"])] {
        let fake = FakeCloud::start();
        let p = project();
        let log = p.dir.path().join("dre.log");
        let yaml = format!("log: {}\n", log.display());
        fake.queue(validate_job(id, &p, &yaml, &reports));
        serve_one(&cloud(&fake), &executor()).unwrap();
        assert!(!log.exists(), "dre never ran");
        let result = fake.posts_to(&format!("/agent/jobs/{id}/result"))[0].json();
        assert_eq!(result["outcome"], "failed");
    }
}

#[test]
fn a_validate_that_prints_no_json_fails_without_its_output() {
    let fake = FakeCloud::start();
    let p = project();
    fake.queue(validate_job("job_v5", &p, "mode: crash\n", &["a"]));
    serve_one(&cloud(&fake), &executor()).unwrap();
    let result = fake.posts_to("/agent/jobs/job_v5/result")[0].json();
    assert_eq!(result["outcome"], "failed");
    assert!(result["error"].as_str().unwrap().contains("exit status: 2"));
    assert!(!result.to_string().contains("boom"));
}

fn schedule_job(id: &str, kind: &str, p: &common::Project, yaml: &str) -> serde_json::Value {
    let mut j = job(id, kind, p, yaml);
    j.as_object_mut().unwrap().remove("report");
    j
}

#[test]
fn serve_once_drains_the_queue_and_stops_at_204_without_a_long_wait() {
    let fake = FakeCloud::start();
    let p = project();
    fake.queue(job("o1", "run", &p, "mode: ok\n"));
    fake.queue(job("o2", "run", &p, "mode: ok\n"));
    let once = Cloud::new(&fake.url, "key-abc").with_wait(Duration::ZERO);

    assert_eq!(dre_agent::serve_once(&once, &executor()).unwrap(), 2);

    assert_eq!(fake.posts_to("/result").len(), 2);
    let polls: Vec<_> = fake
        .seen()
        .into_iter()
        .filter(|s| s.method == "GET")
        .collect();
    assert_eq!(polls.len(), 3, "two jobs, then the 204");
    assert!(polls.iter().all(|s| s.url == "/agent/jobs?wait=0s"));
}

fn agent_bin(url: &str) -> std::process::Command {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_dre-agent"));
    c.env("DRE_CLOUD_URL", url)
        .env("DRE_BIN", fake_dre())
        .env("DRE_AGENT_KEY_FILE", "/nonexistent/dre-agent-key")
        .env_remove("DRE_AGENT_KEY")
        .env_remove("DRE_AGENT_ENROL_TOKEN")
        .arg("--once");
    c
}

#[test]
fn once_runs_the_queue_with_the_key_from_the_environment_and_exits_zero() {
    let fake = FakeCloud::start();
    let p = project();
    fake.queue(job("o3", "run", &p, "mode: ok\n"));
    let out = agent_bin(&fake.url)
        .env("DRE_AGENT_KEY", "env-key")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!String::from_utf8_lossy(&out.stderr).contains("env-key"));
    let result = &fake.posts_to("/agent/jobs/o3/result");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].auth.as_deref(), Some("Bearer env-key"));
    assert!(fake.seen().iter().any(|s| s.url == "/agent/jobs?wait=0s"));
}

#[test]
fn once_exits_non_zero_when_enrolling_or_polling_fails() {
    let fake = FakeCloud::start();
    let bad_token = agent_bin(&fake.url)
        .env("DRE_AGENT_ENROL_TOKEN", "wrong")
        .output()
        .unwrap();
    assert!(!bad_token.status.success());
    let no_key = agent_bin(&fake.url).output().unwrap();
    assert!(!no_key.status.success());
    let unreachable = agent_bin("http://127.0.0.1:1")
        .env("DRE_AGENT_KEY", "k")
        .output()
        .unwrap();
    assert!(!unreachable.status.success());
}

#[test]
fn a_schedule_ls_returns_dres_document_as_is() {
    let fake = FakeCloud::start();
    let p = project();
    let log = p.dir.path().join("dre.log");
    let mut j = schedule_job(
        "s1",
        "schedule_ls",
        &p,
        &format!("log: {}\nmode: ok\n", log.display()),
    );
    j["from"] = "2026-11-29T00:00:00Z".into();
    j["to"] = "2026-12-01T00:00:00Z".into();
    fake.queue(j);
    serve_one(&cloud(&fake), &executor()).unwrap();

    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.contains(
            "args=schedule ls --output json --from=2026-11-29T00:00:00Z --to=2026-12-01T00:00:00Z\n"
        ),
        "{log}"
    );
    let result = fake.posts_to("/agent/jobs/s1/result")[0].json();
    assert_eq!(result["outcome"], "succeeded");
    assert_eq!(result["schedule"]["dre_schedule_version"], 1);
    assert_eq!(
        result["schedule"]["occurrences"][0]["invocation"]["argv"][1],
        "build"
    );
    assert!(result["bindings"].as_array().unwrap().is_empty());
}

#[test]
fn a_schedule_ls_without_a_window_passes_none_and_fails_on_exit_status_or_size() {
    let fake = FakeCloud::start();
    let p = project();
    let log = p.dir.path().join("dre.log");
    fake.queue(schedule_job(
        "s2",
        "schedule_ls",
        &p,
        &format!("log: {}\nmode: ok\n", log.display()),
    ));
    fake.queue(schedule_job("s3", "schedule_ls", &p, "mode: nodoc\n"));
    fake.queue(schedule_job("s4", "schedule_ls", &p, "mode: huge\n"));
    for _ in 0..3 {
        serve_one(&cloud(&fake), &executor()).unwrap();
    }
    assert!(
        std::fs::read_to_string(&log)
            .unwrap()
            .contains("args=schedule ls --output json\n")
    );
    let r3 = fake.posts_to("/agent/jobs/s3/result")[0].json();
    assert_eq!(r3["outcome"], "failed");
    assert!(r3.get("schedule").is_none());
    let r4 = fake.posts_to("/agent/jobs/s4/result")[0].json();
    assert_eq!(r4["outcome"], "failed");
    assert!(r4["error"].as_str().unwrap().contains("1 MB"));
    assert!(r4.get("schedule").is_none());
}

/// A scheduled job carries no files, so the fake `dre`'s YAML is committed in the project.
fn scheduled_job(id: &str, p: &common::Project, command: &[&str]) -> serde_json::Value {
    let mut j = schedule_job(id, "scheduled", p, "");
    j["files"] = serde_json::json!([]);
    j["command"] = serde_json::json!(command);
    j
}

fn scheduled_project(log: &std::path::Path) -> common::Project {
    let yaml = format!("log: {}\nmode: ok\n", log.display());
    common::project_with(&[("reports/self_serve/ar_aging_emea.yml", &yaml)])
}

#[test]
fn a_scheduled_job_runs_a_listed_command_and_reports_bindings() {
    let fake = FakeCloud::start();
    let logs = tempfile::tempdir().unwrap();
    let log = logs.path().join("dre.log");
    let p = scheduled_project(&log);
    fake.queue(scheduled_job("c1", &p, &["build", "--schedule", "nightly"]));
    fake.queue(scheduled_job(
        "c2",
        &p,
        &["build", "--schedule", "nightly", "-s", "ar_aging_emea"],
    ));
    serve_one(&cloud(&fake), &executor()).unwrap();
    serve_one(&cloud(&fake), &executor()).unwrap();

    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.contains("args=schedule ls --output json --from="),
        "{log}"
    );
    assert!(
        log.contains("args=build --schedule nightly --target-path target\n"),
        "{log}"
    );
    assert!(
        log.contains("args=build --schedule nightly -s ar_aging_emea --target-path target\n"),
        "{log}"
    );
    for id in ["c1", "c2"] {
        let r = fake.posts_to(&format!("/agent/jobs/{id}/result"))[0].json();
        assert_eq!(r["outcome"], "succeeded", "{r}");
        assert_eq!(r["rows"], 42);
        assert_eq!(r["bindings"][0]["report"], "ar_aging_emea");
        assert!(r.get("schedule").is_none());
    }
}

#[test]
fn a_scheduled_job_with_files_is_refused() {
    let fake = FakeCloud::start();
    let logs = tempfile::tempdir().unwrap();
    let log = logs.path().join("dre.log");
    let p = scheduled_project(&log);
    let mut j = scheduled_job("f1", &p, &["build", "--schedule", "nightly"]);
    j["files"] = serde_json::json!([{"path": "schedules.yml", "content": "x"}]);
    fake.queue(j);
    serve_one(&cloud(&fake), &executor()).unwrap();
    let r = fake.posts_to("/agent/jobs/f1/result")[0].json();
    assert_eq!(r["outcome"], "failed");
    assert!(!log.exists(), "dre must not run");
}

#[test]
fn a_scheduled_job_with_a_command_not_in_the_schedules_is_refused() {
    let fake = FakeCloud::start();
    let logs = tempfile::tempdir().unwrap();
    let log = logs.path().join("dre.log");
    let p = scheduled_project(&log);
    for (id, cmd) in [
        ("x1", vec!["run", "--select", "everything"]),
        ("x2", vec!["build", "--schedule", "nightly", "--no-deliver"]),
        ("x3", vec![]),
    ] {
        fake.queue(scheduled_job(id, &p, &cmd));
        serve_one(&cloud(&fake), &executor()).unwrap();
        let r = fake.posts_to(&format!("/agent/jobs/{id}/result"))[0].json();
        assert_eq!(r["outcome"], "failed");
        assert_eq!(r["error"], "command not in this commit's schedules");
    }
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(!log.contains("args=run"), "{log}");
    assert!(!log.contains("args=build"), "{log}");
}

#[test]
fn a_validate_that_also_names_a_report_is_refused() {
    let fake = FakeCloud::start();
    let p = project();
    let log = p.dir.path().join("dre.log");
    let mut j = validate_job("job_v6", &p, &format!("log: {}\n", log.display()), &["a"]);
    j["report"] = "a".into();
    fake.queue(j);
    serve_one(&cloud(&fake), &executor()).unwrap();
    assert!(!log.exists(), "dre never ran");
    let result = fake.posts_to("/agent/jobs/job_v6/result")[0].json();
    assert_eq!(result["outcome"], "failed");
}

#[test]
fn a_job_the_agent_cannot_read_still_gets_a_failed_result() {
    let fake = FakeCloud::start();
    let p = project();
    let mut j = job("bad1", "teleport", &p, "mode: ok\n");
    j["reports"] = "not a list".into();
    fake.queue(j);
    fake.queue(job("good1", "run", &p, "mode: ok\n"));
    let once = Cloud::new(&fake.url, "key-abc").with_wait(Duration::ZERO);

    assert_eq!(dre_agent::serve_once(&once, &executor()).unwrap(), 2);

    let bad = fake.posts_to("/agent/jobs/bad1/result")[0].json();
    assert_eq!(bad["outcome"], "failed");
    assert!(bad["error"].as_str().unwrap().contains("refused job bad1"));
    assert_eq!(
        fake.posts_to("/agent/jobs/good1/result")[0].json()["outcome"],
        "succeeded"
    );
}

#[test]
fn a_scheduled_job_says_why_when_dre_cannot_list_the_schedules() {
    let fake = FakeCloud::start();
    let p = common::project_with(&[("reports/self_serve/ar_aging_emea.yml", "mode: nodoc\n")]);
    fake.queue(scheduled_job("n1", &p, &["build", "--schedule", "nightly"]));
    serve_one(&cloud(&fake), &executor()).unwrap();
    let r = fake.posts_to("/agent/jobs/n1/result")[0].json();
    assert_eq!(r["outcome"], "failed");
    assert!(
        r["error"].as_str().unwrap().contains("dre schedule ls"),
        "{r}"
    );
}

#[test]
fn dre_runs_without_the_agents_key_file_or_git_credentials_in_its_environment() {
    let fake = FakeCloud::start();
    let p = project();
    let log = p.dir.path().join("dre.log");
    fake.queue(job(
        "e1",
        "run",
        &p,
        &format!("log: {}\nmode: ok\n", log.display()),
    ));
    let out = agent_bin(&fake.url)
        .env("DRE_AGENT_KEY", "env-key")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "user.name")
        .env("GIT_CONFIG_VALUE_0", "git-secret")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(log.contains("env=|\n"), "{log}");
}

#[test]
fn an_unknown_argument_exits_non_zero_without_polling() {
    let fake = FakeCloud::start();
    let out = agent_bin(&fake.url)
        .env("DRE_AGENT_KEY", "k")
        .arg("--onse")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(fake.seen().is_empty());
}

fn timed_out_result(fake: &FakeCloud, id: &str) -> serde_json::Value {
    fake.posts_to(&format!("/agent/jobs/{id}/result"))[0].json()
}

#[test]
fn a_dre_that_hangs_is_killed_with_its_children_and_the_job_times_out() {
    for kind in ["run", "preview", "validate"] {
        let fake = FakeCloud::start();
        let p = project();
        let id = format!("job_t_{kind}");
        let mut j = job(&id, kind, &p, "mode: sleep\n");
        if kind == "validate" {
            j["report"] = serde_json::Value::Null;
            j["reports"] = serde_json::json!(["a"]);
        }
        fake.queue(j);
        let mut exec = executor();
        exec.job_timeout = Duration::from_secs(1);

        let started = std::time::Instant::now();
        assert!(serve_one(&cloud(&fake), &exec).unwrap());
        // The fake dre's `sleep 30` child holds the pipes: only a group kill returns this fast.
        assert!(started.elapsed() < Duration::from_secs(5), "{kind} hung");

        let result = timed_out_result(&fake, &id);
        assert_eq!(result["outcome"], "timed_out", "{kind}");
        assert_eq!(result["error"], "dre timed out after 1 s", "{kind}");
    }
}

#[test]
fn a_git_fetch_that_hangs_times_out() {
    // A server that accepts and never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let fake = FakeCloud::start();
    let p = project();
    let mut j = job("job_g", "run", &p, "mode: ok\n");
    j["repo_url"] = format!("http://{}/x.git", silent.local_addr().unwrap()).into();
    fake.queue(j);
    let mut exec = executor();
    exec.git_timeout = Duration::from_secs(1);

    let started = std::time::Instant::now();
    assert!(serve_one(&cloud(&fake), &exec).unwrap());
    assert!(started.elapsed() < Duration::from_secs(5));

    let result = timed_out_result(&fake, "job_g");
    assert_eq!(result["outcome"], "timed_out");
    assert_eq!(result["error"], "git timed out after 1 s");
}

#[test]
fn a_run_keeps_its_run_folder_in_the_target_path_and_names_it() {
    let fake = FakeCloud::start();
    let p = project();
    let keep = tempfile::tempdir().unwrap();
    let mut ex = executor();
    ex.target_path = Some(keep.path().to_path_buf());
    fake.queue(job("job_k", "run", &p, "mode: ok\n"));

    assert!(serve_one(&cloud(&fake), &ex).unwrap());

    let result = fake.posts_to("/agent/jobs/job_k/result")[0].json();
    assert_eq!(
        result["bindings"][0]["run"],
        "ar_aging_emea/default/runs/r1"
    );
    let folder = keep.path().join("run/ar_aging_emea/default");
    assert_eq!(
        std::fs::read(folder.join("runs/r1/ar_aging_emea.xlsx")).unwrap(),
        b"preview bytes"
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("current")).unwrap(),
        "r1"
    );
}

/// A kept run folder: an output, its results and its log.
fn kept_run() -> tempfile::TempDir {
    let keep = tempfile::tempdir().unwrap();
    let run = keep.path().join("run/sales/default/runs/r9");
    std::fs::create_dir_all(run.join("rows")).unwrap();
    std::fs::write(run.join("sales.csv"), "region\nEMEA\n").unwrap();
    std::fs::write(run.join("rows/north.csv"), "n\n").unwrap();
    std::fs::write(run.join("run_results.json"), "{}").unwrap();
    std::fs::write(run.join("dre.log"), "log").unwrap();
    keep
}

fn fetch_job(id: &str, runs: &[&str], file: Option<&str>) -> serde_json::Value {
    serde_json::json!({"id": id, "kind": "run_outputs", "repo_url": "", "commit": "",
                       "runs": runs, "file": file})
}

#[test]
fn run_outputs_lists_a_run_folder_then_streams_one_file() {
    let fake = FakeCloud::start();
    let keep = kept_run();
    let mut ex = executor();
    ex.target_path = Some(keep.path().to_path_buf());
    let folder = "sales/default/runs/r9";
    fake.queue(fetch_job("fetch_1", &[folder], None));
    fake.queue(fetch_job(
        "fetch_2",
        &[folder],
        Some("sales/default/runs/r9/sales.csv"),
    ));

    assert!(serve_one(&cloud(&fake), &ex).unwrap());
    let listed = fake.posts_to("/agent/jobs/fetch_1/result")[0].json();
    assert_eq!(listed["outcome"], "succeeded");
    assert_eq!(
        listed["outputs"],
        serde_json::json!([
            {"name": "sales/default/runs/r9/rows/north.csv", "size": 2},
            {"name": "sales/default/runs/r9/sales.csv", "size": 12},
        ])
    );
    assert!(fake.posts_to("/outputs").is_empty());

    assert!(serve_one(&cloud(&fake), &ex).unwrap());
    let up = &fake.posts_to("/agent/jobs/fetch_2/outputs")[0];
    assert!(
        up.url
            .ends_with("path=sales%2Fdefault%2Fruns%2Fr9%2Fsales.csv"),
        "{}",
        up.url
    );
    assert_eq!(up.body, b"region\nEMEA\n");
    let streamed = fake.posts_to("/agent/jobs/fetch_2/result")[0].json();
    assert_eq!(streamed["outcome"], "succeeded");
}

#[test]
fn run_outputs_says_gone_and_refuses_paths_outside_the_run() {
    let fake = FakeCloud::start();
    let keep = kept_run();
    let mut ex = executor();
    ex.target_path = Some(keep.path().to_path_buf());
    let folder = "sales/default/runs/r9";
    fake.queue(fetch_job("fetch_g", &["sales/default/runs/pruned"], None));
    fake.queue(fetch_job(
        "fetch_m",
        &[folder],
        Some("sales/default/runs/r9/missing.csv"),
    ));
    fake.queue(fetch_job(
        "fetch_x",
        &[folder],
        Some("sales/default/runs/r9/../../../../../etc/hosts"),
    ));
    fake.queue(fetch_job(
        "fetch_o",
        &[folder],
        Some("other/default/runs/r1/x.csv"),
    ));
    for _ in 0..4 {
        assert!(serve_one(&cloud(&fake), &ex).unwrap());
    }
    let outcome =
        |id: &str| fake.posts_to(&format!("/agent/jobs/{id}/result"))[0].json()["outcome"].clone();
    assert_eq!(outcome("fetch_g"), "gone");
    assert_eq!(outcome("fetch_m"), "gone");
    assert_eq!(outcome("fetch_x"), "failed");
    assert_eq!(outcome("fetch_o"), "failed");
    assert!(fake.posts_to("/outputs").is_empty());

    // An agent without a target path keeps no run folders.
    fake.queue(fetch_job("fetch_n", &[folder], None));
    assert!(serve_one(&cloud(&fake), &executor()).unwrap());
    let r = fake.posts_to("/agent/jobs/fetch_n/result")[0].json();
    assert_eq!(r["outcome"], "failed");
    assert!(
        r["error"]
            .as_str()
            .unwrap()
            .contains("DRE_AGENT_TARGET_PATH"),
        "{r}"
    );
}

#[test]
fn a_pruned_runs_files_are_read_back_from_a_local_destination_until_that_goes_too() {
    let fake = FakeCloud::start();
    let p = project();
    let keep = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let delivered = out.path().join("ar.xlsx");
    let mut ex = executor();
    ex.target_path = Some(keep.path().to_path_buf());
    fake.queue(job(
        "job_d",
        "run",
        &p,
        &format!("mode: ok\ndeliver: {}\n", delivered.display()),
    ));
    assert!(serve_one(&cloud(&fake), &ex).unwrap());
    let result = fake.posts_to("/agent/jobs/job_d/result")[0].json();
    assert!(
        !result.to_string().contains(&*out.path().to_string_lossy()),
        "where files went stays with the agent: {result}"
    );

    // keep_runs prunes the run folder; the delivered file is still there.
    let folder = "ar_aging_emea/default/runs/r1";
    let name = "ar_aging_emea/default/runs/r1/ar_aging_emea.xlsx";
    std::fs::remove_dir_all(keep.path().join("run").join(folder)).unwrap();
    fake.queue(fetch_job("fetch_l", &[folder], None));
    fake.queue(fetch_job("fetch_f", &[folder], Some(name)));
    assert!(serve_one(&cloud(&fake), &ex).unwrap());
    assert!(serve_one(&cloud(&fake), &ex).unwrap());
    let listed = fake.posts_to("/agent/jobs/fetch_l/result")[0].json();
    assert_eq!(listed["outcome"], "succeeded", "{listed}");
    assert_eq!(
        listed["outputs"],
        serde_json::json!([{"name": name, "size": 13}])
    );
    let up = &fake.posts_to("/agent/jobs/fetch_f/outputs")[0];
    assert_eq!(up.body, b"preview bytes");
    assert_eq!(
        fake.posts_to("/agent/jobs/fetch_f/result")[0].json()["outcome"],
        "succeeded"
    );

    // A file changed since delivery isn't that run's output any more.
    std::fs::write(&delivered, "someone else's").unwrap();
    fake.queue(fetch_job("fetch_c", &[folder], Some(name)));
    assert!(serve_one(&cloud(&fake), &ex).unwrap());
    let changed = fake.posts_to("/agent/jobs/fetch_c/result")[0].json();
    assert_eq!(changed["outcome"], "gone", "{changed}");

    // Neither the run folder nor the destination has it: gone.
    std::fs::remove_file(&delivered).unwrap();
    fake.queue(fetch_job("fetch_g2", &[folder], None));
    fake.queue(fetch_job("fetch_g3", &[folder], Some(name)));
    assert!(serve_one(&cloud(&fake), &ex).unwrap());
    assert!(serve_one(&cloud(&fake), &ex).unwrap());
    for id in ["fetch_g2", "fetch_g3"] {
        let r = fake.posts_to(&format!("/agent/jobs/{id}/result"))[0].json();
        assert_eq!(r["outcome"], "gone", "{id}: {r}");
    }
    assert_eq!(fake.posts_to("/outputs").len(), 1);
}

#[test]
fn a_reproduce_runs_without_delivering_and_streams_only_the_asked_file() {
    let fake = FakeCloud::start();
    let p = project();
    let keep = tempfile::tempdir().unwrap();
    let out = tempfile::tempdir().unwrap();
    let delivered = out.path().join("ar.xlsx");
    let log = p.dir.path().join("dre.log");
    let mut ex = executor();
    ex.target_path = Some(keep.path().to_path_buf());
    let mut j = job(
        "job_r",
        "reproduce",
        &p,
        &format!(
            "log: {}\nmode: ok\ndeliver: {}\n",
            log.display(),
            delivered.display()
        ),
    );
    j["set"] = "emea".into();
    j["file"] = "ar_aging_emea.xlsx".into();
    fake.queue(j);
    let mut other = job("job_n", "reproduce", &p, "mode: ok\n");
    other["file"] = "gone.csv".into();
    fake.queue(other);

    assert!(serve_one(&cloud(&fake), &ex).unwrap());
    let log = std::fs::read_to_string(&log).unwrap();
    assert!(
        log.contains(
            "args=run --select ar_aging_emea --set emea --no-deliver --target-path target"
        ),
        "{log}"
    );
    assert!(!delivered.exists(), "a re-produce delivers nothing");
    assert!(
        !keep.path().join("run").exists(),
        "a re-produce keeps no run folder"
    );
    let up = fake.posts_to("/agent/jobs/job_r/outputs");
    assert_eq!(up.len(), 1);
    assert_eq!(up[0].body, b"preview bytes");
    let result = fake.posts_to("/agent/jobs/job_r/result")[0].json();
    assert_eq!(result["outcome"], "succeeded");
    assert_eq!(
        result["outputs"][0]["name"],
        "ar_aging_emea/default/runs/r1/ar_aging_emea.xlsx"
    );

    // The report no longer makes that file: said so, nothing sent.
    assert!(serve_one(&cloud(&fake), &ex).unwrap());
    assert!(fake.posts_to("/agent/jobs/job_n/outputs").is_empty());
    let r = fake.posts_to("/agent/jobs/job_n/result")[0].json();
    assert_eq!(r["outcome"], "failed");
    assert!(r["error"].as_str().unwrap().contains("gone.csv"), "{r}");
}
