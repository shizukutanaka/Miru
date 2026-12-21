//! Regression tests for display environment-variable presence semantics.
//!
//! These are process-level tests because the dangerous case is selecting a
//! real local capture bridge when the operator only left an empty DISPLAY in
//! the environment.

use miru_agent::{AgentToken, Capability};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

fn valid_token() -> String {
    let key = ed25519_dalek::SigningKey::generate(&mut rand::rngs::OsRng);
    AgentToken::issue(
        &key,
        "display-env-test",
        [Capability::ScreenRead].into_iter().collect(),
        std::time::Duration::from_secs(60),
        None,
    )
    .to_string()
}

static AUDIT_SEQ: AtomicUsize = AtomicUsize::new(0);

fn run_with_display(value: Option<&str>) -> Output {
    let seq = AUDIT_SEQ.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("miru-mcp-display-env-{}-{seq}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let audit = dir.join("audit.log");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_miru-mcp"));
    cmd.env("MIRU_AGENT_TOKEN", valid_token())
        .env("MIRU_INSECURE_NO_PARENT_CHECK", "1")
        .env("MIRU_AUDIT_LOG", &audit)
        .env("MIRU_LOG", "info")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("MIRU_HOST_DEVICE_ID")
        .env_remove("MIRU_DISPLAY_IDX")
        .env_remove("MIRU_FORCE_LOCAL")
        .env_remove("MIRU_ALLOW_STUB")
        .stdin(Stdio::null());
    if let Some(v) = value {
        cmd.env("DISPLAY", v);
    }
    let out = cmd.output().expect("run miru-mcp");
    let _ = std::fs::remove_dir_all(&dir);
    out
}

#[test]
fn empty_display_does_not_select_the_local_bridge() {
    for value in [None, Some("")] {
        let out = run_with_display(value);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("no host configured"),
            "DISPLAY={value:?} must not enable the local bridge; stderr: {stderr}"
        );
        assert!(
            !stderr.contains("LocalBridge: real capture/input"),
            "DISPLAY={value:?} unexpectedly enabled the local bridge; stderr: {stderr}"
        );
    }

    let out = run_with_display(Some(":99"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("LocalBridge: real capture/input"),
        "a non-empty DISPLAY must select the local bridge; stderr: {stderr}"
    );
}
