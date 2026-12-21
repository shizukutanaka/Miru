//! Miru Host — picks up identity, registers, awaits viewers.

use anyhow::Result;
use miru_auth::{AclStore, DeviceIdentity};
use miru_capture::ScreenCapturer as _; // trait import for .displays()
use miru_common::session::DeviceId;
use parking_lot::Mutex;
use std::sync::Arc;
use tracing::info;

#[cfg(feature = "agent")]
mod agent_handler;
mod audio_loop;
mod backpressure;
mod capture_loop;
mod headless;
mod input_handler;
mod metrics;
#[allow(dead_code)]
mod qos_bbr;
mod recording;
mod safe_fs;
mod session;
mod ui;

use session::HostConfig;

pub(crate) fn numeric_env_or_default<T>(name: &str, default: T) -> Result<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    match std::env::var(name) {
        Ok(raw) => raw
            .parse::<T>()
            .map_err(|e| anyhow::anyhow!("invalid numeric value for {name}={raw:?}: {e}")),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(anyhow::anyhow!("invalid non-Unicode value for {name}"))
        }
    }
}

fn parse_boolean_env_value(name: &str, raw: &str) -> Result<bool> {
    if raw.is_empty() {
        return Ok(false);
    }
    if raw == "1" || raw.eq_ignore_ascii_case("true") {
        return Ok(true);
    }
    if raw == "0" || raw.eq_ignore_ascii_case("false") {
        return Ok(false);
    }
    Err(anyhow::anyhow!(
        "invalid boolean value for {name}={raw:?}; expected 1, true, 0, false, or empty"
    ))
}

pub(crate) fn boolean_env_or_default(name: &str, default: bool) -> Result<bool> {
    match std::env::var(name) {
        Ok(raw) => parse_boolean_env_value(name, &raw),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err(anyhow::anyhow!("invalid non-Unicode value for {name}"))
        }
    }
}

fn require_pairing_confirm_from_env() -> Result<bool> {
    boolean_env_or_default("MIRU_REQUIRE_PAIRING_CONFIRM", false)
}

#[tokio::main]
async fn main() -> Result<()> {
    // Lightweight subcommand dispatch (no clap — zero-dep philosophy).
    // `miru-host audit verify|show [path]` inspects the agent audit log without
    // starting the daemon. Default (no args) runs the host daemon.
    let args: Vec<String> = std::env::args().collect();
    // Both subcommands operate on the agent token/audit machinery, which is
    // not compiled into the default build (ADR 0022).
    #[cfg(feature = "agent")]
    if args.get(1).map(|s| s.as_str()) == Some("audit") {
        return run_audit_command(&args[2..]);
    }
    #[cfg(feature = "agent")]
    if args.get(1).map(|s| s.as_str()) == Some("token") {
        return run_token_command(&args[2..]);
    }
    if args.get(1).map(|s| s.as_str()) == Some("service") {
        return run_service_command(&args[2..]);
    }

    let is_headless = headless::detect_headless()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("MIRU_LOG").unwrap_or_else(|_| "miru_host=debug,info".to_string()),
        )
        .init();
    if is_headless {
        info!("Headless mode detected (no display environment variable set)");
    }

    let config_dir = dirs::config_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("miru");
    std::fs::create_dir_all(&config_dir)?;

    // Identity (Ed25519, persistent)
    let identity = Arc::new(DeviceIdentity::load_or_create(
        &config_dir.join("identity"),
    )?);

    // ACL (TOFU peer database)
    let acl = Arc::new(Mutex::new(
        AclStore::load(&config_dir.join("acl.json")).unwrap_or_else(|e| {
            tracing::warn!("ACL load failed: {}; starting with empty trusted-peer list", e);
            AclStore::default()
        }),
    ));

    // Device ID
    let device_id = load_or_create_device_id(&config_dir)?;

    info!("Miru Host v{}", miru_common::APP_VERSION);
    info!("Device ID:   {}", device_id);
    info!("Fingerprint: {}", identity.pubkey_fingerprint());

    // Probe capture — graceful on headless servers.
    match miru_capture::create_capturer() {
        Ok(cap) => match cap.displays() {
            Ok(displays) if displays.is_empty() => info!("No displays found (headless mode)"),
            Ok(displays) => {
                for d in &displays {
                    info!(
                        "Display {}: {}×{} @ {}Hz [{}]{}",
                        d.index,
                        d.width,
                        d.height,
                        d.refresh_hz,
                        d.name,
                        if d.primary { " (primary)" } else { "" }
                    );
                }
            }
            Err(e) => tracing::warn!("display enumeration: {}", e),
        },
        Err(e) => tracing::warn!(
            "Screen capture unavailable (headless?): {}. \
             Set DISPLAY=:99 and start Xvfb for screen sharing.",
            e
        ),
    }

    // Print available codecs
    let codecs = miru_codec::available_codecs();
    info!("Codecs: {:?}", codecs);
    // Detection only — printing this next to the codec list read as "these are
    // in use". Nothing here is wired into Encoder::new yet.
    let hw = miru_codec::probe_hw();
    if !hw.is_empty() {
        for h in &hw {
            info!("HW encoder detected (not yet used): {} → {:?}", h.name(), h.codecs());
        }
    }

    // Print startup banner (Device ID + fingerprint for out-of-band verification).
    ui::print_banner(&device_id, &identity);

    // Default to a local signal server — Miru is self-hosted by design (see
    // CLAUDE.md), and `signal.miru.app` was a placeholder domain that was
    // never registered. Set MIRU_SIGNAL to point at a real deployment.
    let signal_url =
        std::env::var("MIRU_SIGNAL").unwrap_or_else(|_| "ws://localhost:21115/ws".to_string());
    info!("Signal: {}", signal_url);

    // Apply OS-level sandboxing AFTER all privileged init is done.
    // - Identity and ACL files are already open (read-write access captured).
    // - Network sockets are opened inside session::run — sandbox must allow TCP.
    // - Screen capture requires no additional filesystem paths on Linux/macOS.
    // We deliberately continue on sandbox failure (non-fatal) but log loudly so
    // operators know when a layer didn't engage.
    let sandbox_policy = miru_sandbox::Policy::host_daemon()
        .add_rw(&config_dir) // audit log, ACL, identity
        .add_ro("/usr") // dynamically-linked libs
        .add_ro("/lib")
        .add_ro("/lib64")
        .add_ro("/etc/ssl") // TLS CA bundles
        .add_ro("/etc/resolv.conf");
    match miru_sandbox::apply(&sandbox_policy) {
        Ok(outcome) => {
            info!(
                "Sandbox: fs={} net={} syscall={}",
                outcome.fs_restricted, outcome.net_restricted, outcome.syscall_restricted
            );
            for note in &outcome.notes {
                info!("  sandbox: {}", note);
            }
        }
        Err(e) => {
            tracing::warn!("Sandbox apply failed (non-fatal): {}", e);
        }
    }

    // Start mDNS discovery — announce ourselves on the LAN and browse for peers.
    // Non-fatal: a LAN without multicast or a firewall blocking mDNS must not
    // prevent the signal-server flow from working.
    let rdv_port: u16 = numeric_env_or_default("MIRU_RDV_PORT", 21115)?;
    let discovery = {
        use miru_constellation::{DeviceCapabilities, FormFactor};
        use miru_discovery::{Discovery, LocalAdvertisement};
        let advert = LocalAdvertisement {
            device_id: device_id.0.clone(),
            constellation_pubkey: String::new(), // no constellation in v0.1
            friendly_name: std::env::var("MIRU_FRIENDLY_NAME")
                .unwrap_or_else(|_| format!("Miru Host ({device_id})")),
            form_factor: FormFactor::Desktop,
            port: rdv_port,
            capabilities: DeviceCapabilities {
                displays: vec![],
                has_microphone: false,
                has_speakers: false,
                has_camera: false,
                // What this build can encode, not what silicon is present.
                has_hw_encode: miru_codec::has_hw_encode(),
                battery_pct: None,
                form_factor: FormFactor::Desktop,
                friendly_name: String::new(),
                os_family: std::env::consts::OS.to_string(),
            },
        };
        match Discovery::start(advert) {
            Ok(d) => {
                info!("mDNS discovery started (port {})", rdv_port);
                Some(d)
            }
            Err(e) => {
                tracing::warn!("mDNS discovery unavailable (non-fatal): {}", e);
                None
            }
        }
    };

    let config = HostConfig {
        identity,
        acl,
        config_dir,
        require_pairing_confirm: require_pairing_confirm_from_env()?,
    };
    let result = session::run(device_id, signal_url, config).await;

    if let Some(d) = discovery {
        d.shutdown();
    }

    result
}

fn load_or_create_device_id(dir: &std::path::Path) -> Result<DeviceId> {
    let path = dir.join("device_id");
    if path.exists() {
        let stored = std::fs::read_to_string(&path)?.trim().to_string();
        if is_valid_device_id(&stored) {
            return Ok(DeviceId(stored));
        }

        let corrupt_path = dir.join("device_id.corrupt");
        match std::fs::rename(&path, &corrupt_path) {
            Ok(()) => tracing::warn!(
                "Corrupt device_id at {} moved to {}; generating a new device ID",
                path.display(),
                corrupt_path.display()
            ),
            Err(e) => tracing::warn!(
                "Corrupt device_id at {} could not be moved to {} ({}); generating a new device ID",
                path.display(),
                corrupt_path.display(),
                e
            ),
        }
    }

    let id = DeviceId::new();
    std::fs::write(&path, id.0.as_str())?;
    Ok(id)
}

fn is_valid_device_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 9
        && bytes[4] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 4 || b.is_ascii_hexdigit())
}

/// `miru-host audit <verify|show> [path]` — inspect the agent audit log.
/// Zero-dep CLI: no clap, just positional args. Defaults the log path to the
/// standard config dir if not given.
#[cfg(feature = "agent")]
fn run_audit_command(args: &[String]) -> Result<()> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("help");
    let default_path = dirs::config_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("miru")
        .join("agent_audit.log");
    let path = args
        .get(1)
        .map(std::path::PathBuf::from)
        .unwrap_or(default_path);

    match sub {
        "verify" => {
            if !path.exists() {
                println!(
                    "No audit log at {} (no agent activity yet).",
                    path.display()
                );
                return Ok(());
            }
            match miru_agent::audit::verify_path(&path) {
                Ok(n) => {
                    println!("✓ Audit chain VALID: {n} entries, hash-chain intact.");
                    println!("  {}", path.display());
                    Ok(())
                }
                Err(e) => {
                    eprintln!("✗ Audit chain BROKEN: {e}");
                    eprintln!(
                        "  The log at {} has been tampered with or truncated.",
                        path.display()
                    );
                    std::process::exit(1);
                }
            }
        }
        "show" => {
            if !path.exists() {
                println!("No audit log at {}.", path.display());
                return Ok(());
            }
            let entries = match miru_agent::audit::read_all_verified(&path) {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("✗ Cannot show — audit chain BROKEN: {e}");
                    std::process::exit(1);
                }
            };
            println!(
                "Audit log: {} ({} entries, chain verified)",
                path.display(),
                entries.len()
            );
            for e in &entries {
                let confirmed = match e.confirmed {
                    Some(true) => "confirmed",
                    Some(false) => "declined",
                    None => "-",
                };
                println!(
                    "  #{:<4} {:<14} {:<13} {:<9} {}",
                    e.seq,
                    format!("{:?}", e.capability),
                    format!("{:?}", e.outcome),
                    confirmed,
                    e.action,
                );
            }
            Ok(())
        }
        _ => {
            println!("Usage: miru-host audit <verify|show> [log-path]");
            println!("  verify  Check the hash-chain integrity of the audit log.");
            println!("  show    Print all audit entries (verifies chain first).");
            Ok(())
        }
    }
}

/// Convert a CLI TTL in hours to seconds without overflowing. Token issuance
/// applies the documented 15-minute security cap afterwards, so saturating the
/// representation here does not widen the accepted TTL domain; it only prevents
/// huge-but-parseable hour values from panicking (debug) or wrapping (release).
#[cfg(feature = "agent")]
fn ttl_hours_to_seconds(ttl_hours: u64) -> u64 {
    ttl_hours.saturating_mul(3600)
}

/// `miru-host token issue [--cap <c1,c2,...>] [--ttl-hours N] [--label L]`
/// Mints an agent capability token signed by this host's identity, for use in
/// an MCP client config (`MIRU_AGENT_TOKEN`). Without `--cap`, issues the safe
/// assistant default (screen read + pointer + typing; no shell/file write).
#[cfg(feature = "agent")]
fn run_token_command(args: &[String]) -> Result<()> {
    use miru_agent::{AgentToken, Capability};
    use std::collections::HashSet;

    let sub = args.first().map(|s| s.as_str()).unwrap_or("help");
    if sub != "issue" {
        println!("Usage: miru-host token issue [--cap c1,c2,...] [--ttl-hours N] [--label L]");
        println!("  Capabilities: screen_read pointer_move pointer_click key_type key_combo");
        println!("                clipboard_read clipboard_write file_read file_write");
        println!("                shell_exec open_url");
        println!("  Default (no --cap): safe assistant set (read screen + pointer + typing).");
        return Ok(());
    }

    // Parse flags.
    let mut cap_str: Option<String> = None;
    let mut ttl_hours: u64 = 8;
    let mut label = "miru-cli".to_string();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--cap" => {
                cap_str = args.get(i + 1).cloned();
                i += 2;
            }
            "--ttl-hours" => {
                let Some(raw) = args.get(i + 1) else {
                    eprintln!("--ttl-hours requires a value");
                    std::process::exit(2);
                };
                ttl_hours = match raw.parse() {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("invalid --ttl-hours value {raw:?}: {e}");
                        std::process::exit(2);
                    }
                };
                i += 2;
            }
            "--label" => {
                label = args.get(i + 1).cloned().unwrap_or(label);
                i += 2;
            }
            other => {
                eprintln!("unknown flag: {other}");
                std::process::exit(2);
            }
        }
    }

    let caps: HashSet<Capability> = match cap_str {
        None => Capability::assistant_default(),
        Some(s) => {
            let parsed: HashSet<Capability> = s
                .split(',')
                .filter_map(|c| parse_capability(c.trim()))
                .collect();
            if parsed.is_empty() {
                eprintln!("no valid capabilities in '{s}'");
                std::process::exit(2);
            }
            parsed
        }
    };

    // Load this host's identity (same key the daemon verifies tokens against).
    let config_dir = dirs::config_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("miru");
    std::fs::create_dir_all(&config_dir)?;
    let identity = DeviceIdentity::load_or_create(&config_dir.join("identity"))?;

    let requested_secs = ttl_hours_to_seconds(ttl_hours);
    let token = AgentToken::issue(
        &identity.signing_key,
        label,
        caps.clone(),
        std::time::Duration::from_secs(requested_secs),
        None,
    );

    // Print the token + guidance to stdout.
    let mut cap_names: Vec<String> = caps.iter().map(|c| format!("{c:?}")).collect();
    cap_names.sort();
    // Use the actual TTL from the issued token — issue() clamps to MAX_TTL_SECS (15 min).
    let actual_ttl_secs = token.seconds_remaining();
    eprintln!("Issued agent token:");
    eprintln!("  capabilities: {}", cap_names.join(", "));
    if actual_ttl_secs < requested_secs {
        eprintln!(
            "  ttl:          {}min (capped from {}h; max is {}min per security policy)",
            actual_ttl_secs / 60,
            ttl_hours,
            miru_agent::token::MAX_TTL_SECS / 60,
        );
    } else {
        eprintln!("  ttl:          {}min", actual_ttl_secs / 60);
    }
    eprintln!("  issuer:       {}", identity.pubkey_fingerprint());
    eprintln!("  Set this in your MCP client config as MIRU_AGENT_TOKEN:");
    // The token itself goes to stdout alone, so it can be piped/captured.
    println!("{token}");
    Ok(())
}

/// `miru-host service <install|uninstall|print-unit>`
/// Manages the system service for running miru-host at boot.
fn run_service_command(args: &[String]) -> Result<()> {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("help");
    match sub {
        "print-unit" | "print" => {
            #[cfg(target_os = "linux")]
            {
                print!("{}", headless::systemd_unit());
            }
            #[cfg(target_os = "macos")]
            {
                print!("{}", headless::launchd_plist());
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                eprintln!("service unit generation not supported on this platform");
            }
        }
        "install" => {
            #[cfg(target_os = "linux")]
            {
                let unit = headless::systemd_unit();
                let path = "/etc/systemd/system/miru-host.service";
                std::fs::write(path, unit)?;
                println!("Wrote {path}");
                println!("Run: systemctl daemon-reload && systemctl enable --now miru-host");
            }
            #[cfg(target_os = "macos")]
            {
                let plist = headless::launchd_plist();
                let path = "/Library/LaunchDaemons/app.miru.host.plist";
                std::fs::write(path, plist)?;
                println!("Wrote {path}");
                println!("Run: launchctl load {path}");
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                eprintln!("service install not supported on this platform");
            }
        }
        _ => {
            println!("Usage: miru-host service <print-unit|install>");
            println!("  print-unit   Print the systemd unit / launchd plist to stdout");
            println!("  install      Write the unit file and print activation instructions");
        }
    }
    Ok(())
}

#[cfg(feature = "agent")]
fn parse_capability(s: &str) -> Option<miru_agent::Capability> {
    use miru_agent::Capability::*;
    Some(match s {
        "screen_read" => ScreenRead,
        "pointer_move" => PointerMove,
        "pointer_click" => PointerClick,
        "key_type" => KeyType,
        "key_combo" => KeyCombo,
        "clipboard_read" => ClipboardRead,
        "clipboard_write" => ClipboardWrite,
        "file_read" => FileRead,
        "file_write" => FileWrite,
        "shell_exec" => ShellExec,
        "open_url" => OpenUrl,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_device_id_file_generates_and_saves_one() -> Result<()> {
        let dir = tempfile::tempdir()?;

        let id = load_or_create_device_id(dir.path())?;

        assert!(is_valid_device_id(&id.0));
        assert_eq!(std::fs::read_to_string(dir.path().join("device_id"))?, id.0);
        assert!(!dir.path().join("device_id.corrupt").exists());
        Ok(())
    }

    #[test]
    fn valid_device_id_file_is_reused_without_backup() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("device_id"), "AB12-CD34")?;

        let id = load_or_create_device_id(dir.path())?;

        assert_eq!(id.0, "AB12-CD34");
        assert_eq!(std::fs::read_to_string(dir.path().join("device_id"))?, "AB12-CD34");
        assert!(!dir.path().join("device_id.corrupt").exists());
        Ok(())
    }

    #[test]
    fn empty_device_id_file_is_backed_up_and_regenerated() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("device_id"), "")?;

        let id = load_or_create_device_id(dir.path())?;

        assert!(is_valid_device_id(&id.0));
        assert_eq!(std::fs::read_to_string(dir.path().join("device_id"))?, id.0);
        assert_eq!(std::fs::read_to_string(dir.path().join("device_id.corrupt"))?, "");
        Ok(())
    }

    #[test]
    fn malformed_device_id_file_is_backed_up_and_regenerated() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("device_id"), "not-a-valid-id")?;

        let id = load_or_create_device_id(dir.path())?;

        assert!(is_valid_device_id(&id.0));
        assert_eq!(std::fs::read_to_string(dir.path().join("device_id"))?, id.0);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("device_id.corrupt"))?,
            "not-a-valid-id"
        );
        Ok(())
    }

    #[test]
    fn malformed_numeric_env_is_an_error_not_the_default() {
        let name = "MIRU_HOST_TEST_NUMERIC_ENV";
        std::env::set_var(name, "not-a-number");
        let result = numeric_env_or_default(name, 7u16);
        std::env::remove_var(name);
        assert!(result.is_err());
    }

    #[test]
    fn boolean_value_matrix_is_explicit() {
        for (raw, expected) in [
            ("", false),
            ("0", false),
            ("false", false),
            ("FALSE", false),
            ("1", true),
            ("true", true),
            ("TRUE", true),
        ] {
            assert_eq!(
                parse_boolean_env_value("MIRU_TEST_BOOL", raw).unwrap(),
                expected,
                "value {raw:?}"
            );
        }
        for raw in ["yes", "on", "off", "2", " true", "false "] {
            assert!(
                parse_boolean_env_value("MIRU_TEST_BOOL", raw).is_err(),
                "malformed value {raw:?} must not coerce to a boolean"
            );
        }
    }

    #[test]
    fn malformed_boolean_env_is_an_error_not_the_default() {
        let name = "MIRU_HOST_TEST_BOOLEAN_ENV";
        std::env::set_var(name, "yes");
        let result = boolean_env_or_default(name, false);
        std::env::remove_var(name);
        assert!(result.is_err());
    }

    #[test]
    fn missing_boolean_env_uses_the_default() {
        let name = "MIRU_HOST_TEST_MISSING_BOOLEAN_ENV";
        std::env::remove_var(name);
        assert!(!boolean_env_or_default(name, false).unwrap());
    }

    #[test]
    fn pairing_confirm_switch_honors_explicit_false_forms() {
        let name = "MIRU_REQUIRE_PAIRING_CONFIRM";
        let original = std::env::var_os(name);
        for (raw, expected) in [
            ("", false),
            ("0", false),
            ("false", false),
            ("1", true),
            ("true", true),
        ] {
            std::env::set_var(name, raw);
            assert_eq!(
                require_pairing_confirm_from_env().unwrap(),
                expected,
                "value {raw:?}"
            );
        }
        std::env::set_var(name, "yes");
        assert!(require_pairing_confirm_from_env().is_err());
        match original {
            Some(v) => std::env::set_var(name, v),
            None => std::env::remove_var(name),
        }
    }

    #[cfg(feature = "agent")]
    #[test]
    fn huge_token_ttl_hours_saturate_before_the_security_cap() {
        assert_eq!(ttl_hours_to_seconds(2), 7200);
        assert_eq!(ttl_hours_to_seconds(u64::MAX), u64::MAX);
    }
}
