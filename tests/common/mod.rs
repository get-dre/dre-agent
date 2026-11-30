//! A fake DRE Cloud (an in-process HTTP server), a fake `dre` and a throwaway git project.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

/// One request the fake Cloud received.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    pub url: String,
    pub auth: Option<String>,
    pub chunked: bool,
    pub body: Vec<u8>,
}

impl Seen {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).expect("JSON body")
    }
}

pub struct FakeCloud {
    pub url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    jobs: Arc<Mutex<VecDeque<serde_json::Value>>>,
}

impl FakeCloud {
    /// Serves `POST /agent/enrol` (token `enrol-123` → key `key-abc`), `GET /agent/jobs`
    /// (the queued jobs, then 204) and accepts every other POST.
    pub fn start() -> Self {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr().to_ip().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let jobs = Arc::new(Mutex::new(VecDeque::new()));
        let (s, j) = (seen.clone(), jobs.clone());
        thread::spawn(move || {
            while let Ok(mut req) = server.recv() {
                let header = |req: &tiny_http::Request, name: &'static str| {
                    req.headers()
                        .iter()
                        .find(|h| h.field.equiv(name))
                        .map(|h| h.value.to_string())
                };
                let auth = header(&req, "Authorization");
                let chunked =
                    header(&req, "Transfer-Encoding").is_some_and(|v| v.contains("chunked"));
                let mut body = Vec::new();
                req.as_reader().read_to_end(&mut body).unwrap();
                let seen = Seen {
                    method: req.method().to_string(),
                    url: req.url().to_string(),
                    auth,
                    chunked,
                    body,
                };
                s.lock().unwrap().push(seen.clone());
                let json = |v: serde_json::Value| {
                    tiny_http::Response::from_string(v.to_string()).with_header(
                        "Content-Type: application/json"
                            .parse::<tiny_http::Header>()
                            .unwrap(),
                    )
                };
                let resp = match (seen.method.as_str(), seen.url.split('?').next().unwrap()) {
                    ("POST", "/agent/enrol") => {
                        let token = seen.json()["token"].as_str().unwrap_or("").to_string();
                        if token == "enrol-123" {
                            json(serde_json::json!({"agent_id": "agt_1", "agent_key": "key-abc"}))
                        } else {
                            json(serde_json::json!({"error": "bad token"})).with_status_code(401)
                        }
                    }
                    ("GET", "/agent/jobs") => match j.lock().unwrap().pop_front() {
                        Some(job) => json(job),
                        None => json(serde_json::json!({})).with_status_code(204),
                    },
                    _ => json(serde_json::json!({})),
                };
                let _ = req.respond(resp);
            }
        });
        FakeCloud { url, seen, jobs }
    }

    pub fn queue(&self, job: serde_json::Value) {
        self.jobs.lock().unwrap().push_back(job);
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    pub fn posts_to(&self, suffix: &str) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|s| s.method == "POST" && s.url.split('?').next().unwrap().ends_with(suffix))
            .collect()
    }
}

/// The fake `dre` script.
pub fn fake_dre() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-dre")
}

/// A git repo with a `dre_project.yml`, plus its head commit (as a `file://` URL and a sha).
pub struct Project {
    pub dir: tempfile::TempDir,
    pub url: String,
    pub commit: String,
}

pub fn project() -> Project {
    project_with(&[])
}

/// `project()` with these extra files committed too.
pub fn project_with(files: &[(&str, &str)]) -> Project {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    std::fs::write(dir.path().join("dre_project.yml"), "name: demo\n").unwrap();
    for (path, content) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "commit",
        "-qm",
        "init",
    ]);
    git(&["config", "uploadpack.allowAnySHA1InWant", "true"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let url = format!("file://{}", dir.path().display());
    Project { dir, url, commit }
}

/// A job whose self-serve YAML tells the fake `dre` how to behave and where to log.
pub fn job(id: &str, kind: &str, p: &Project, yaml: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "kind": kind,
        "repo_url": p.url,
        "commit": p.commit,
        "report": "ar_aging_emea",
        "files": [{"path": "reports/self_serve/ar_aging_emea.yml", "content": yaml}],
    })
}
