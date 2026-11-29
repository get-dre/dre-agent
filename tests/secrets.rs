//! Its own test binary: it sets a process environment variable, the way a customer passes
//! warehouse credentials to the agent.

mod common;

use std::time::Duration;

use common::{FakeCloud, fake_dre, job, project};
use dre_agent::{Cloud, Executor, serve_one};

#[test]
fn credentials_in_the_environment_never_reach_cloud() {
    const SECRET: &str = "hunter2-warehouse-password";
    // SAFETY: the only test in this binary, set before any thread reads the environment.
    unsafe {
        std::env::set_var("DRE_TEST_SECRET", SECRET);
        std::env::set_var("DRE_AGENT_KEY", "agent-key-in-env");
    }

    let fake = FakeCloud::start();
    let p = project();
    for (id, mode) in [("ok", "ok"), ("fail", "fail"), ("crash", "crash")] {
        fake.queue(job(id, "preview", &p, &format!("mode: {mode}\n")));
    }
    let cloud = Cloud::new(&fake.url, "key-abc").with_wait(Duration::from_secs(1));
    let ex = Executor::new(fake_dre());
    for _ in 0..3 {
        assert!(serve_one(&cloud, &ex).unwrap());
    }

    let seen = fake.seen();
    assert_eq!(fake.posts_to("/result").len(), 3);
    for s in &seen {
        let text = format!(
            "{} {:?} {}",
            s.url,
            s.auth,
            String::from_utf8_lossy(&s.body)
        );
        assert!(!text.contains(SECRET), "leaked in {text}");
    }
    let failed = fake.posts_to("/agent/jobs/fail/result")[0].json();
    // dre never sees the agent's own key either (the fake appends it to its error).
    assert_eq!(failed["error"], "connection refused");
}
