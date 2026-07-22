use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(1);

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("op-cache-test-{}-{id}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn write_executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_mode(0o700);
    fs::set_permissions(path, permissions).unwrap();
}

fn wait_for_socket(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if UnixStream::connect(path).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("daemon did not listen on {}", path.display());
}

fn start_daemon(config_path: &Path, context: &str) -> Daemon {
    let daemon = Command::new(env!("CARGO_BIN_EXE_op-cache"))
        .arg("daemon-foreground")
        .env("OP_CACHE_CONFIG", config_path)
        .env("OP_CACHE_TEST_CONTEXT", context)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    Daemon(daemon)
}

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
        assert!(String::from_utf8_lossy(&output.stderr).contains("desktop unavailable"));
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
}
