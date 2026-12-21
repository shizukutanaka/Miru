//! Regression tests for boolean environment-variable semantics in the MCP binary.
//!
//! These are process-level tests because the dangerous case is activation of a
//! safety bypass by a value an operator intended to mean "off".

use miru_agent::{AgentToken, Capability};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

fn run_with_parent_bypass_value(value: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_miru-mcp"));
    cmd.env("MIRU_AGENT_TOKEN", "x")
        .env("MIRU_LOG", "error")
        .env_remove("MIRU_INSECURE_NO_PARENT_CHECK")
        .stdin(Stdio::null());
    if let Some(v) = value {
        cmd.env("MIRU_INSECURE_NO_PARENT_CHECK", v);
    }
    cmd.output().expect("run miru-mcp")
}

#[test]
fn insecure_parent_bypass_requires_an_explicit_true_value() {
    for value in [None, Some(""), Some("0"), Some("false")] {
        let out = run_with_parent_bypass_value(value);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("parent process verification failed"),
            "value {value:?} must not bypass the parent check; stderr: {stderr}"
        );
    }

    for value in [Some("1"), Some("true")] {
        let out = run_with_parent_bypass_value(value);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("malformed token"),
            "value {value:?} should bypass the parent check and reach token parsing; stderr: {stderr}"
        );
    }

    let out = run_with_parent_bypass_value(Some("yes"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("invalid boolean value for MIRU_INSECURE_NO_PARENT_CHECK"),
        "malformed boolean must fail closed with an explicit error; stderr: {stderr}"
    );
}

fn valid_token() -> String {
    let key = ed25519_dalek::SigningKey::generate(&mut rand::rngs::OsRng);
    AgentToken::issue(
        &key,
        "boolean-env-test",
        [Capability::ScreenRead].into_iter().collect(),
        std::time::Duration::from_secs(60),
        None,
    )
    .to_string()
}

static AUDIT_SEQ: AtomicUsize = AtomicUsize::new(0);

fn run_headless_with(token: &str, var: &str, value: Option<&str>) -> Output {
    let seq = AUDIT_SEQ.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("miru-mcp-boolean-env-{}-{seq}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let audit = dir.join("audit.log");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_miru-mcp"));
    cmd.env("MIRU_AGENT_TOKEN", token)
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
        cmd.env(var, v);
    }
    let out = cmd.output().expect("run miru-mcp");
    let _ = std::fs::remove_dir_all(&dir);
    out
}

fn assert_bridge_switch_matrix(var: &str, enabled_marker: &str) {
    let token = valid_token();
    for value in [None, Some(""), Some("0"), Some("false")] {
        let out = run_headless_with(&token, var, value);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("no host configured"),
            "{var}={value:?} must not enable the bridge; stderr: {stderr}"
        );
        assert!(
            !stderr.contains(enabled_marker),
            "{var}={value:?} unexpectedly enabled the bridge; stderr: {stderr}"
        );
    }

    for value in [Some("1"), Some("true")] {
        let out = run_headless_with(&token, var, value);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(enabled_marker),
            "{var}={value:?} should enable the bridge; stderr: {stderr}"
        );
    }

    let out = run_headless_with(&token, var, Some("yes"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!("invalid boolean value for {var}")),
        "malformed {var} must be an explicit error; stderr: {stderr}"
    );
}

#[test]
fn allow_stub_requires_an_explicit_true_value() {
    assert_bridge_switch_matrix("MIRU_ALLOW_STUB", "StubBridge: MIRU_ALLOW_STUB set");
}

#[test]
fn force_local_requires_an_explicit_true_value() {
    assert_bridge_switch_matrix("MIRU_FORCE_LOCAL", "LocalBridge: real capture/input");
}
