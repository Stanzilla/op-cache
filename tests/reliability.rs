mod common;
use common::{assert_success, wait_for_file, Fixture};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn control_commands_do_not_start_a_daemon_or_read_a_secret() {
    let fixture = Fixture::new("touch \"$PROBE_DIR/called\"; printf fixture", "");
    for args in [
        &["status"][..],
        &["doctor", "--json"],
        &["clear"],
        &["stop"],
    ] {
        assert_success(&fixture.run(args));
        assert!(!fixture.socket.exists());
        assert!(!fixture.path("called").exists());
    }
    assert!(!fixture.run(&["stats"]).status.success());
    let doctor: serde_json::Value =
        serde_json::from_slice(&fixture.run(&["doctor", "--json"]).stdout).unwrap();
    assert_eq!(doctor["daemon_state"], "stopped");
}

#[test]
fn stale_pid_does_not_break_status_or_stop() {
    let mut fixture = Fixture::new("printf fixture", "");
    fixture.start();
    fs::write(fixture.socket.with_extension("pid"), "999999999\n").unwrap();
    let status = fixture.run(&["status"]);
    assert_success(&status);
    assert!(String::from_utf8_lossy(&status.stdout).contains("daemon running"));
    assert_success(&fixture.run(&["stop"]));
    assert!(!fixture.socket.exists());
}

#[test]
fn auto_start_coalesces_across_processes_and_uses_private_files() {
    let fixture = Fixture::new(
        "printf run >> \"$PROBE_DIR/calls\"; sleep 0.2; printf fixture",
        "",
    );
    let clients: Vec<_> = (0..8)
        .map(|_| {
            fixture
                .command()
                .args(["read", "op://vault/item/field"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in clients {
        let output = child.wait_with_output().unwrap();
        assert_success(&output);
        assert_eq!(output.stdout, b"fixture");
    }
    assert_eq!(fs::read_to_string(fixture.path("calls")).unwrap(), "run");
    for extension in ["sock", "pid", "log", "spawn.lock", "daemon.lock"] {
        let meta = fs::metadata(fixture.socket.with_extension(extension)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn timeout_kills_the_child_and_its_descendant_before_retry() {
    let mut fixture = Fixture::new(
        "sleep 3; touch \"$PROBE_DIR/late\"; printf fixture",
        "op_timeout_seconds: 2\n",
    );
    fixture.start();
    let output = fixture.run(&["read", "op://vault/item/field"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("timed out"));
    thread::sleep(Duration::from_millis(1200));
    assert!(!fixture.path("late").exists());
    let stats: serde_json::Value =
        serde_json::from_slice(&fixture.run(&["stats", "--json"]).stdout).unwrap();
    assert_eq!(stats["timeouts"], 1);
}

#[test]
fn sigterm_cancels_backend_and_releases_the_lease() {
    let mut fixture = Fixture::new(
        "touch \"$PROBE_DIR/started\"; sleep 1; touch \"$PROBE_DIR/late\"; printf fixture",
        "",
    );
    fixture.start();
    let child = fixture
        .command()
        .args(["read", "op://vault/item/field"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_file(&fixture.path("started"));
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    thread::sleep(Duration::from_millis(1100));
    assert!(!fixture.path("late").exists());
    let stats: serde_json::Value =
        serde_json::from_slice(&fixture.run(&["stats", "--json"]).stdout).unwrap();
    assert_eq!(stats["in_flight"], 0);
}

#[test]
fn clear_cancels_pending_work_and_cannot_restore_old_values() {
    let mut fixture = Fixture::new("printf run >> \"$PROBE_DIR/calls\"; touch \"$PROBE_DIR/started\"; while [ ! -f \"$PROBE_DIR/release\" ]; do sleep 0.01; done; printf fixture", "");
    fixture.start();
    let child = fixture
        .command()
        .args(["read", "op://vault/item/field"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_file(&fixture.path("started"));
    assert_success(&fixture.run(&["clear"]));
    assert!(!child.wait_with_output().unwrap().status.success());
    fs::write(fixture.path("release"), "").unwrap();
    assert_success(&fixture.run(&["read", "op://vault/item/field"]));
    assert_eq!(fs::read_to_string(fixture.path("calls")).unwrap(), "runrun");
}

#[test]
fn refresh_updates_only_the_requested_reference_without_printing_it() {
    let mut fixture = Fixture::new(
        "printf run >> \"$PROBE_DIR/calls\"; cat \"$PROBE_DIR/value\"",
        "",
    );
    fs::write(fixture.path("value"), "first-fixture").unwrap();
    fixture.start();
    for reference in ["op://vault/item/a", "op://vault/item/b"] {
        assert_success(&fixture.run(&["read", reference]));
    }
    fs::write(fixture.path("value"), "new-fixture").unwrap();
    let refresh = fixture.run(&["refresh", "op://vault/item/a"]);
    assert_success(&refresh);
    assert_eq!(refresh.stdout, b"reference refreshed\n");
    assert_eq!(
        fixture.run(&["read", "op://vault/item/a"]).stdout,
        b"new-fixture"
    );
    assert_eq!(
        fixture.run(&["read", "op://vault/item/b"]).stdout,
        b"first-fixture"
    );
    assert_eq!(
        fs::read_to_string(fixture.path("calls")).unwrap(),
        "runrunrun"
    );
}

#[test]
fn failures_have_a_short_cooldown_and_refresh_bypasses_it() {
    let mut fixture = Fixture::new("printf run >> \"$PROBE_DIR/calls\"; if [ ! -f \"$PROBE_DIR/repaired\" ]; then printf unavailable >&2; exit 1; fi; printf fixture", "");
    fixture.start();
    for _ in 0..3 {
        assert!(!fixture
            .run(&["read", "op://vault/item/field"])
            .status
            .success());
    }
    assert_eq!(fs::read_to_string(fixture.path("calls")).unwrap(), "run");
    fs::write(fixture.path("repaired"), "").unwrap();
    assert_success(&fixture.run(&["refresh", "op://vault/item/field"]));
    let stats: serde_json::Value =
        serde_json::from_slice(&fixture.run(&["stats", "--json"]).stdout).unwrap();
    assert_eq!(stats["backend_calls"], 2);
    assert_eq!(stats["cooldown_hits"], 2);
    assert_eq!(stats["failures"], 1);
}

#[test]
fn distinct_clients_serialize_cold_reads() {
    let mut fixture = Fixture::new("mkdir \"$PROBE_DIR/active\" || exit 1; sleep 0.1; rmdir \"$PROBE_DIR/active\"; printf fixture", "");
    fixture.start();
    let clients: Vec<_> = (0..8)
        .map(|i| {
            fixture
                .command()
                .args(["read", &format!("op://vault/item/field{i}")])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in clients {
        assert_success(&child.wait_with_output().unwrap());
    }
}

#[test]
fn account_flags_and_authentication_contexts_remain_separate() {
    let mut fixture = Fixture::new(
        "printf '%s' \"$OP_CONFIG_DIR\"; for arg in \"$@\"; do printf ':%s' \"$arg\"; done",
        "",
    );
    fixture.start();
    let explicit = fixture
        .command()
        .env("OP_ACCOUNT", "environment")
        .args(["read", "op://vault/item/field", "--account", "explicit"])
        .output()
        .unwrap();
    assert_success(&explicit);
    assert!(String::from_utf8_lossy(&explicit.stdout).ends_with(":--account:explicit"));
    let inherited = fixture
        .command()
        .env("OP_ACCOUNT", "environment")
        .args(["read", "op://vault/item/field"])
        .output()
        .unwrap();
    assert_success(&inherited);
    assert!(String::from_utf8_lossy(&inherited.stdout).ends_with(":--account:environment"));
    let a = fixture
        .command()
        .env("OP_CONFIG_DIR", "context-a")
        .args(["read", "op://vault/item/field"])
        .output()
        .unwrap();
    let b = fixture
        .command()
        .env("OP_CONFIG_DIR", "context-b")
        .args(["read", "op://vault/item/field"])
        .output()
        .unwrap();
    assert_success(&a);
    assert_success(&b);
    assert_ne!(a.stdout, b.stdout);
}

#[test]
fn service_credentials_do_not_share_values_and_ambiguous_auth_is_rejected() {
    let mut fixture = Fixture::new("printf '%s' \"$OP_SERVICE_ACCOUNT_TOKEN\"", "");
    fixture.start();
    for value in ["fake-service-a", "fake-service-b"] {
        let output = fixture
            .command()
            .env("OP_SERVICE_ACCOUNT_TOKEN", value)
            .args(["read", "op://vault/item/field"])
            .output()
            .unwrap();
        assert_success(&output);
        assert_eq!(output.stdout, value.as_bytes());
    }
    let output = fixture
        .command()
        .env("OP_SERVICE_ACCOUNT_TOKEN", "fake-service-a")
        .env("OP_CONNECT_HOST", "https://example.invalid")
        .env("OP_CONNECT_TOKEN", "fake-connect")
        .args(["read", "op://vault/item/field"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("fake-service-a"));
}

#[test]
fn exact_text_is_preserved_and_binary_secrets_fail_explicitly() {
    let mut fixture = Fixture::new("printf 'fixture  \\n'", "");
    fixture.start();
    assert_eq!(
        fixture.run(&["read", "op://vault/item/field"]).stdout,
        b"fixture  \n"
    );
    common::write_executable(&fixture.path("fake-op"), "#!/bin/sh\nprintf '\\377'\n");
    let output = fixture.run(&["read", "op://vault/item/binary"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("UTF-8"));
}

#[test]
fn explicit_injection_resolves_only_selected_values_and_preserves_environment_bytes() {
    let mut fixture = Fixture::new("printf run >> \"$PROBE_DIR/calls\"; printf fixture", "");
    fixture.start();
    let output = fixture.command().env("UNRELATED", "op://vault/unavailable/field")
        .env("NON_UTF8", std::ffi::OsStr::from_bytes(b"\xff"))
        .args(["run", "--secret", "TOKEN=op://vault/item/field", "--secret", "ALSO=op://vault/item/field", "--", "/bin/sh", "-c",
            "test \"$TOKEN\" = fixture && test \"$ALSO\" = fixture && test \"$UNRELATED\" = op://vault/unavailable/field && test \"${NON_UTF8+x}\" = x"])
        .output().unwrap();
    assert_success(&output);
    assert_eq!(fs::read_to_string(fixture.path("calls")).unwrap(), "run");
}

#[test]
fn malformed_or_failed_injection_never_starts_the_child() {
    let mut fixture = Fixture::new("printf unavailable >&2; exit 1", "");
    fixture.start();
    for args in [
        vec!["--secret", "TOKEN=plaintext"],
        vec!["--secret", "1TOKEN=op://vault/item/field"],
        vec![
            "--secret",
            "TOKEN=op://vault/item/field",
            "--secret",
            "TOKEN=op://vault/item/other",
        ],
        vec!["--secret", "TOKEN=op://vault/item/field"],
    ] {
        let mut command = vec!["run"];
        command.extend(args);
        command.extend(["--", "/bin/sh", "-c", "touch \"$PROBE_DIR/child\""]);
        assert!(!fixture.run(&command).status.success());
        assert!(!fixture.path("child").exists());
    }
}

#[test]
fn no_reference_passthrough_preserves_bytes_and_child_exit_status() {
    let fixture = Fixture::new("printf fixture", "");
    let output = fixture
        .command()
        .env("NON_UTF8", std::ffi::OsStr::from_bytes(b"\xff"))
        .args([
            "run",
            "--",
            "/bin/sh",
            "-c",
            "test \"${NON_UTF8+x}\" = x || exit 1; exit 42",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(42));
    assert!(!fixture.socket.exists());
}

#[test]
fn unresponsive_socket_has_a_bounded_health_deadline() {
    let fixture = Fixture::new("printf fixture", "");
    let listener = std::os::unix::net::UnixListener::bind(&fixture.socket).unwrap();
    let before = Instant::now();
    let output = fixture.run(&["doctor", "--json"]);
    assert_success(&output);
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["error_code"], "rpc_timeout");
    assert!(before.elapsed() < Duration::from_secs(3));
    drop(listener);
    fs::remove_file(&fixture.socket).unwrap();
}

#[test]
fn invalid_configuration_fails_without_touching_the_default_cache() {
    let fixture = Fixture::new("printf fixture", "unknown_setting: true\n");
    assert!(!fixture.run(&["doctor", "--json"]).status.success());
    fs::remove_file(&fixture.config).unwrap();
    assert!(!fixture.run(&["status"]).status.success());
    assert!(!fixture.socket.exists());
}

#[test]
fn runtime_symlinks_are_rejected_without_changing_the_target() {
    let fixture = Fixture::new("printf fixture", "");
    let target = fixture.path("target");
    fs::write(&target, "unchanged").unwrap();
    symlink(&target, fixture.socket.with_extension("daemon.lock")).unwrap();
    assert!(!fixture.run(&["daemon-foreground"]).status.success());
    assert_eq!(fs::read_to_string(&target).unwrap(), "unchanged");
}

#[test]
fn changing_the_implicit_selected_account_does_not_reuse_the_previous_value() {
    let mut fixture = Fixture::new("cat \"$PROBE_DIR/value\"", "");
    fixture.start();
    let account_dir = fixture.path("accounts");
    fs::create_dir(&account_dir).unwrap();
    fs::write(account_dir.join("config"), r#"{"latest_signin":"a"}"#).unwrap();
    fs::write(fixture.path("value"), "a-fixture").unwrap();
    let a = fixture
        .command()
        .env("OP_CONFIG_DIR", &account_dir)
        .args(["read", "op://vault/item/field"])
        .output()
        .unwrap();
    assert_success(&a);
    assert_eq!(a.stdout, b"a-fixture");
    fs::write(account_dir.join("config"), r#"{"latest_signin":"b"}"#).unwrap();
    fs::write(fixture.path("value"), "b-fixture").unwrap();
    let b = fixture
        .command()
        .env("OP_CONFIG_DIR", &account_dir)
        .args(["read", "op://vault/item/field"])
        .output()
        .unwrap();
    assert_success(&b);
    assert_eq!(b.stdout, b"b-fixture");
}

#[test]
fn legacy_endpoint_is_reported_without_replacing_it() {
    use std::io::{Read, Write};
    let fixture = Fixture::new("touch \"$PROBE_DIR/called\"", "");
    let listener = std::os::unix::net::UnixListener::bind(&fixture.socket).unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut header = [0; 4];
        stream.read_exact(&mut header).unwrap();
        let mut message = vec![0; u32::from_be_bytes(header) as usize];
        stream.read_exact(&mut message).unwrap();
        let response = rmp_serde::to_vec("Pong").unwrap();
        stream
            .write_all(&(response.len() as u32).to_be_bytes())
            .unwrap();
        stream.write_all(&response).unwrap();
    });
    let output = fixture.run(&["read", "op://vault/item/field"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("handshake"));
    assert!(!fixture.path("called").exists());
    assert!(fixture.socket.exists());
    server.join().unwrap();
    fs::remove_file(&fixture.socket).unwrap();
}

#[test]
fn expiration_and_eviction_are_visible_without_secret_values_in_diagnostics() {
    let mut fixture = Fixture::new(
        "printf confidential-fixture",
        "ttl_seconds: 1\nmax_entries: 1\n",
    );
    fixture.start();
    for reference in ["op://vault/item/a", "op://vault/item/b"] {
        assert_success(&fixture.run(&["read", reference]));
    }
    let stats: serde_json::Value =
        serde_json::from_slice(&fixture.run(&["stats", "--json"]).stdout).unwrap();
    assert!(stats["entries"].as_u64().unwrap() <= 1);
    assert!(stats["evictions"].as_u64().unwrap() >= 1);
    thread::sleep(Duration::from_millis(1100));
    let doctor = fixture.run(&["doctor", "--json"]);
    assert_success(&doctor);
    assert!(!String::from_utf8_lossy(&doctor.stdout).contains("confidential-fixture"));
    let report: serde_json::Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert!(report["stats"]["expirations"].as_u64().unwrap() >= 1);
}

#[test]
fn one_time_passwords_are_not_reused_from_cache() {
    let mut fixture = Fixture::new("printf run >> \"$PROBE_DIR/calls\"; printf fixture", "");
    fixture.start();
    for _ in 0..2 {
        assert_success(&fixture.run(&["read", "op://vault/item/password?attribute=otp"]));
    }
    assert_eq!(fs::read_to_string(fixture.path("calls")).unwrap(), "runrun");
}

#[test]
fn backend_failure_output_is_never_printed_or_cached_verbatim() {
    let fixture = Fixture::new("printf 'synthetic-secret-sentinel\\n' >&2; exit 1", "");
    for _ in 0..2 {
        let output = fixture.run(&["read", "op://vault/item/token"]);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(!error.contains("synthetic-secret-sentinel"));
        assert!(error.contains("backend output withheld"));
    }
    let log = fs::read_to_string(fixture.socket.with_extension("log")).unwrap();
    assert!(!log.contains("synthetic-secret-sentinel"));
    let stats = fixture.run(&["stats", "--json"]);
    let stats: serde_json::Value = serde_json::from_slice(&stats.stdout).unwrap();
    assert_eq!(stats["backend_calls"], 1);
    assert_eq!(stats["cooldown_hits"], 1);
}

#[test]
fn failed_worker_start_does_not_publish_health_or_leave_a_worker() {
    let fixture = Fixture::new("printf value", "");
    let protected = fixture.path("protected");
    fs::write(&protected, "unchanged").unwrap();
    std::os::unix::fs::symlink(&protected, fixture.socket.with_extension("log")).unwrap();
    let output = fixture.run(&["read", "op://vault/item/token"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("startup exceeded"));
    assert!(!fixture.socket.exists());
    assert!(!fixture.socket.with_extension("pid").exists());
    assert_eq!(fs::read_to_string(&protected).unwrap(), "unchanged");
    fs::remove_file(fixture.socket.with_extension("log")).unwrap();
    assert_success(&fixture.run(&["read", "op://vault/item/token"]));
}

#[test]
fn stopping_daemon_during_a_long_lived_child_does_not_leave_a_zombie() {
    let fixture = Fixture::new("printf value", "");
    let mut client = fixture
        .command()
        .args([
            "run",
            "--secret",
            "TOKEN=op://vault/item/token",
            "--",
            "/bin/sleep",
            "30",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    common::wait_for_file(&fixture.socket.with_extension("pid"));
    let pid: i32 = fs::read_to_string(fixture.socket.with_extension("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_success(&fixture.run(&["stop"]));
    let deadline = Instant::now() + Duration::from_secs(3);
    while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    let reaped = unsafe { libc::kill(pid, 0) } != 0;
    let child_alive = client.try_wait().unwrap().is_none();
    let _ = client.kill();
    let _ = client.wait();
    assert!(child_alive, "test requires the consumer to remain alive");
    assert!(
        reaped,
        "stopped daemon must be reaped without waiting for the consumer"
    );
}
