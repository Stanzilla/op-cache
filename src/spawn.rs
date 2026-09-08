use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio::net::UnixStream;
use tokio::time::{sleep, timeout, Instant};

use crate::{
    config::Config,
    error::Error,
    protocol::{self, read_message, write_message, Request, Response},
    runtime::{prepare_directory, FileLock},
};

// Keep the actual worker owned until its protocol handshake succeeds. Every
// failure or cancellation kills and reaps it, including helper descendants.
struct StartingWorker(Option<Child>);
impl Drop for StartingWorker {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

async fn ready(config: &Config) -> Result<u32, Error> {
    timeout(config.rpc_timeout(), async {
        let mut stream = UnixStream::connect(&config.socket_path).await?;
        if stream.peer_cred()?.uid() != unsafe { libc::geteuid() } {
            return Err(Error::Protocol("daemon is owned by another user".into()));
        }
        write_message(
            &mut stream,
            &Request::Hello {
                protocol: protocol::VERSION,
            },
        )
        .await?;
        match read_message::<_, Response>(&mut stream).await? {
            Response::Hello(info) if info.protocol == protocol::VERSION => Ok(info.pid),
            _ => Err(Error::Protocol(
                "incompatible daemon; an explicit restart is required".into(),
            )),
        }
    })
    .await
    .map_err(|_| Error::RpcTimeout("startup handshake"))?
}

pub async fn ensure_daemon_running(config: &Config) -> Result<(), Error> {
    prepare_directory(config).map_err(|error| Error::SpawnFailed(error.to_string()))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let lock_path = config.socket_path.with_extension("spawn.lock");
    let _lock = loop {
        match FileLock::try_acquire(&lock_path) {
            Ok(Some(lock)) => break lock,
            Ok(None) if Instant::now() < deadline => sleep(Duration::from_millis(25)).await,
            Ok(None) => return Err(Error::DaemonStartTimeout),
            Err(error) => return Err(Error::SpawnFailed(error.to_string())),
        }
    };
    match ready(config).await {
        Ok(_) => return Ok(()),
        Err(Error::ConnectionFailed(error))
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) => {}
        Err(error) => return Err(error),
    }
    let exe = std::env::current_exe().map_err(|error| Error::SpawnFailed(error.to_string()))?;
    let mut command = Command::new(exe);
    command
        .arg("daemon-worker")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Only the worker leaves the terminal session. The client still runs op in
    // the original desktop context, and credentials never enter the worker env.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.env_clear();
    for name in ["HOME", "XDG_CONFIG_HOME"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    if std::env::var_os("OP_CACHE_CONFIG").is_some() {
        command.env(
            "OP_CACHE_CONFIG",
            Config::config_path().map_err(|e| Error::SpawnFailed(e.to_string()))?,
        );
    }
    let mut worker = StartingWorker(Some(
        command
            .spawn()
            .map_err(|error| Error::SpawnFailed(error.to_string()))?,
    ));
    let pid = worker.0.as_ref().unwrap().id();
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|error| Error::SpawnFailed(error.to_string()))?;
    let readiness = async {
        while Instant::now() < deadline {
            if worker
                .0
                .as_mut()
                .unwrap()
                .try_wait()
                .map_err(|e| Error::SpawnFailed(e.to_string()))?
                .is_some_and(|status| !status.success())
            {
                return Err(Error::SpawnFailed(
                    "daemon launcher exited before readiness; check its runtime directory and log"
                        .into(),
                ));
            }
            if timeout(
                deadline.saturating_duration_since(Instant::now()),
                ready(config),
            )
            .await
            .is_ok_and(|result| {
                result
                    .is_ok_and(|ready_pid| unsafe { libc::getpgid(ready_pid as i32) } == pid as i32)
            }) {
                // The launcher exits immediately after fork. Reap it before the
                // caller can exec a long-lived command. The daemon is OS-reparented.
                let _ = worker.0.as_mut().unwrap().wait();
                worker.0.take();
                return Ok(());
            }
            sleep(Duration::from_millis(25)).await;
        }
        Err(Error::DaemonStartTimeout)
    };
    tokio::select! {
        result = readiness => result,
        _ = tokio::signal::ctrl_c() => Err(Error::SpawnFailed("startup interrupted; worker group terminated".into())),
        _ = terminate.recv() => Err(Error::SpawnFailed("startup terminated; worker group terminated".into())),
    }
}
