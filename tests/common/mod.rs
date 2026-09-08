#![allow(dead_code)] // Shared by several integration-test binaries.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(1);

pub struct TestDir(pub PathBuf);

impl TestDir {
    pub fn new() -> Self {
        let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("op-cache-test-{}-{id}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub struct Daemon(pub Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn write_executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    let mut permissions = fs::metadata(path).unwrap().permissions();
    permissions.set_mode(0o700);
    fs::set_permissions(path, permissions).unwrap();
}

pub fn wait_for_socket(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if UnixStream::connect(path).is_ok() {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    panic!("daemon did not listen on {}", path.display());
}

pub fn start_daemon(config_path: &Path, context: &str) -> Daemon {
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

pub struct Fixture {
    pub dir: TestDir,
    pub config: PathBuf,
    pub socket: PathBuf,
    daemon: Option<Daemon>,
}

impl Fixture {
    pub fn new(body: &str, settings: &str) -> Self {
        let dir = TestDir::new();
        let config = dir.0.join("config.yaml");
        let socket = dir.0.join("cache.sock");
        let op = dir.0.join("fake-op");
        write_executable(&op, &format!("#!/bin/sh\n{body}\n"));
        let mut settings_map: serde_yaml::Mapping = serde_yaml::from_str(&format!(
            "socket_path: {}\nop_path: {}\nop_timeout_seconds: 5\nqueue_timeout_seconds: 20\n",
            socket.display(),
            op.display()
        ))
        .unwrap();
        if !settings.is_empty() {
            settings_map.extend(serde_yaml::from_str::<serde_yaml::Mapping>(settings).unwrap());
        }
        fs::write(&config, serde_yaml::to_string(&settings_map).unwrap()).unwrap();
        Self {
            dir,
            config,
            socket,
            daemon: None,
        }
    }

    pub fn start(&mut self) {
        self.daemon = Some(start_daemon(&self.config, "daemon"));
        wait_for_socket(&self.socket);
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_op-cache"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("OP_") {
                command.env_remove(key);
            }
        }
        command
            .env("OP_CACHE_CONFIG", &self.config)
            .env("PROBE_DIR", &self.dir.0);
        command
    }

    pub fn run(&self, args: &[&str]) -> std::process::Output {
        let mut child = self
            .command()
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if child.try_wait().unwrap().is_some() {
                return child.wait_with_output().unwrap();
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("client exceeded test deadline: {args:?}");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.0.join(name)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Also stop an auto-started daemon. This never addresses the live cache.
        if self.socket.exists() {
            let _ = self.run(&["stop"]);
        }
    }
}

pub fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "file did not appear: {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

pub fn assert_success(output: &std::process::Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
