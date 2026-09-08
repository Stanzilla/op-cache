mod common;
use common::{start_daemon, wait_for_socket, write_executable, TestDir};
use std::fs;
use std::process::{Command, Stdio};

#[test]
fn op_read_uses_the_calling_clients_desktop_context() {
    let test_dir = TestDir::new();
    let socket_path = test_dir.0.join("op-cache.sock");
    let config_path = test_dir.0.join("config.yaml");
    let op_path = test_dir.0.join("fake-op");

    write_executable(
        &op_path,
        "#!/bin/sh\nprintf '%s' \"$OP_CACHE_TEST_CONTEXT\"\n",
    );
    fs::write(
        &config_path,
        format!(
            "socket_path: {}\nop_path: {}\nop_timeout_seconds: 5\n",
            socket_path.display(),
            op_path.display()
        ),
    )
    .unwrap();

    let _daemon = start_daemon(&config_path, "daemon");
    wait_for_socket(&socket_path);

    let output = Command::new(env!("CARGO_BIN_EXE_op-cache"))
        .args(["read", "op://vault/item/field"])
        .env("OP_CACHE_CONFIG", &config_path)
        .env("OP_CACHE_TEST_CONTEXT", "client")
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), "client");
}

#[test]
fn concurrent_misses_execute_op_once_in_a_client() {
    let test_dir = TestDir::new();
    let socket_path = test_dir.0.join("op-cache.sock");
    let config_path = test_dir.0.join("config.yaml");
    let op_path = test_dir.0.join("fake-op");
    let counter_path = test_dir.0.join("invocations");

    write_executable(
        &op_path,
        "#!/bin/sh\nprintf 'run\\n' >> \"$OP_CACHE_TEST_COUNTER\"\nsleep 0.2\nprintf '%s' \"$OP_CACHE_TEST_CONTEXT\"\n",
    );
    fs::write(
        &config_path,
        format!(
            "socket_path: {}\nop_path: {}\nop_timeout_seconds: 5\n",
            socket_path.display(),
            op_path.display()
        ),
    )
    .unwrap();

    let _daemon = start_daemon(&config_path, "daemon");
    wait_for_socket(&socket_path);

    let mut clients = Vec::new();
    for _ in 0..8 {
        clients.push(
            Command::new(env!("CARGO_BIN_EXE_op-cache"))
                .args(["read", "op://vault/item/field"])
                .env("OP_CACHE_CONFIG", &config_path)
                .env("OP_CACHE_TEST_CONTEXT", "client")
                .env("OP_CACHE_TEST_COUNTER", &counter_path)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }

    for client in clients {
        let output = client.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "client");
    }

    let invocations = fs::read_to_string(counter_path).unwrap();
    assert_eq!(invocations.lines().count(), 1);
}

#[test]
fn concurrent_failures_share_one_client_side_op_result() {
    let test_dir = TestDir::new();
    let socket_path = test_dir.0.join("op-cache.sock");
    let config_path = test_dir.0.join("config.yaml");
    let op_path = test_dir.0.join("fake-op");
    let counter_path = test_dir.0.join("invocations");

    write_executable(
        &op_path,
        "#!/bin/sh\nprintf 'run\\n' >> \"$OP_CACHE_TEST_COUNTER\"\nsleep 0.2\nprintf 'desktop unavailable\\n' >&2\nexit 1\n",
    );
    fs::write(
        &config_path,
        format!(
            "socket_path: {}\nop_path: {}\nop_timeout_seconds: 5\n",
            socket_path.display(),
            op_path.display()
        ),
    )
    .unwrap();

    let _daemon = start_daemon(&config_path, "daemon");
    wait_for_socket(&socket_path);

    let mut clients = Vec::new();
    for _ in 0..8 {
        clients.push(
            Command::new(env!("CARGO_BIN_EXE_op-cache"))
                .args(["read", "op://vault/item/field"])
                .env("OP_CACHE_CONFIG", &config_path)
                .env("OP_CACHE_TEST_CONTEXT", "client")
                .env("OP_CACHE_TEST_COUNTER", &counter_path)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }

    for client in clients {
        let output = client.wait_with_output().unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("backend output withheld"));
    }

    let invocations = fs::read_to_string(counter_path).unwrap();
    assert_eq!(invocations.lines().count(), 1);
}

#[test]
fn second_daemon_cannot_replace_an_active_socket() {
    let test_dir = TestDir::new();
    let socket_path = test_dir.0.join("op-cache.sock");
    let config_path = test_dir.0.join("config.yaml");
    let op_path = test_dir.0.join("fake-op");

    write_executable(&op_path, "#!/bin/sh\nprintf 'ok'\n");
    fs::write(
        &config_path,
        format!(
            "socket_path: {}\nop_path: {}\nop_timeout_seconds: 5\n",
            socket_path.display(),
            op_path.display()
        ),
    )
    .unwrap();

    let _daemon = start_daemon(&config_path, "first");
    wait_for_socket(&socket_path);

    let second = Command::new(env!("CARGO_BIN_EXE_op-cache"))
        .arg("daemon-foreground")
        .env("OP_CACHE_CONFIG", &config_path)
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert!(
        String::from_utf8_lossy(&second.stderr).contains("daemon already listening"),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );

    let read = Command::new(env!("CARGO_BIN_EXE_op-cache"))
        .args(["read", "op://vault/item/field"])
        .env("OP_CACHE_CONFIG", &config_path)
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&read.stdout), "ok");
    let status = Command::new(env!("CARGO_BIN_EXE_op-cache"))
        .arg("status")
        .env("OP_CACHE_CONFIG", &config_path)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&status.stdout).contains("daemon running"));
    let stop = Command::new(env!("CARGO_BIN_EXE_op-cache"))
        .arg("stop")
        .env("OP_CACHE_CONFIG", &config_path)
        .output()
        .unwrap();
    assert!(stop.status.success());
    assert!(!socket_path.exists());
}
