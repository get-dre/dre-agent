//! The DRE Cloud side of the wire protocol (docs/protocol.md): enrol, long-poll for jobs, stream
//! preview outputs, post the result. Everything is outbound HTTPS from the agent.

use std::io::Read;
use std::time::Duration;

use serde::Deserialize;

use crate::job::JobResult;

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// A Cloud connection, signed in with the agent key.
pub struct Cloud {
    base: String,
    key: String,
    wait: Duration,
    http: ureq::Agent,
}

#[derive(Deserialize)]
struct Enrolled {
    agent_key: String,
}

impl Cloud {
    /// Swap a one-time enrol token for this agent's key. Cloud keeps only the token's hash and
    /// burns it; the agent sends it this once and then uses the key.
    pub fn enrol(base: &str, token: &str, name: &str) -> Result<String, Error> {
        let body = serde_json::json!({
            "token": token,
            "name": name,
            "version": env!("CARGO_PKG_VERSION"),
        });
        let mut resp = http(Duration::from_secs(30))
            .post(format!("{}/agent/enrol", base.trim_end_matches('/')))
            .send_json(&body)?;
        Ok(resp.body_mut().read_json::<Enrolled>()?.agent_key)
    }

    pub fn new(base: &str, key: &str) -> Self {
        let cloud = Cloud {
            base: base.trim_end_matches('/').to_string(),
            key: key.to_string(),
            wait: Duration::ZERO,
            http: ureq::Agent::new_with_defaults(),
        };
        cloud.with_wait(Duration::from_secs(30))
    }

    /// How long Cloud may hold a job poll open.
    pub fn with_wait(mut self, wait: Duration) -> Self {
        self.wait = wait;
        // Leave room past the wait for Cloud's answer; uploads of a 50 MB preview fit too.
        self.http = http(wait + Duration::from_secs(60));
        self
    }

    /// `GET /agent/jobs?wait=30s`: the next job, or `None` when Cloud had none in the wait.
    /// The job is raw JSON: one the agent can't read still gets a result (`Executor::refuse`).
    pub fn next_job(&self) -> Result<Option<serde_json::Value>, Error> {
        let url = format!("{}/agent/jobs?wait={}s", self.base, self.wait.as_secs());
        let mut resp = self
            .http
            .get(url)
            .header("Authorization", self.auth())
            .call()?;
        if resp.status().as_u16() == 204 {
            return Ok(None);
        }
        Ok(Some(resp.body_mut().read_json()?))
    }

    /// `POST /agent/jobs/{id}/outputs?path=<name>`: one preview output, as a chunked body.
    pub fn upload_output(&self, job: &str, name: &str, mut body: impl Read) -> Result<(), Error> {
        let url = format!(
            "{}/agent/jobs/{}/outputs?path={}",
            self.base,
            enc(job),
            enc(name)
        );
        self.http
            .post(url)
            .header("Authorization", self.auth())
            .header("Content-Type", "application/octet-stream")
            .send(ureq::SendBody::from_reader(&mut body))?;
        Ok(())
    }

    /// `POST /agent/jobs/{id}/result`: the job's metadata. Never rows.
    pub fn post_result(&self, job: &str, result: &JobResult) -> Result<(), Error> {
        let url = format!("{}/agent/jobs/{}/result", self.base, enc(job));
        self.http
            .post(url)
            .header("Authorization", self.auth())
            .send_json(result)?;
        Ok(())
    }

    fn auth(&self) -> String {
        format!("Bearer {}", self.key)
    }
}

fn http(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .build()
        .into()
}

/// Percent-encode a path segment or query value.
fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}
