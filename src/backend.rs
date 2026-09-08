use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::time::timeout;

use crate::identity::Identity;
use crate::protocol::{read_message, FailureKind, Resolution, Response, MAX_MESSAGE_BYTES};

// The process group includes any helper descendants. It preserves the calling
// terminal session, unlike setsid(), and can be terminated as one unit.
struct ProcessGroup(u32);
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        unsafe {
            libc::kill(-(self.0 as i32), libc::SIGKILL);
        }
    }
}

pub async fn read(
    identity: &Identity,
    reference: &str,
    seconds: u64,
    stream: &mut UnixStream,
) -> Resolution {
    let mut command = Command::new(&identity.op_path);
    command
        .args(["read", reference, "--no-newline"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    if let Some(account) = &identity.account {
        command.args(["--account", account]);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return Resolution::error(
                FailureKind::Backend,
                format!("failed to execute op: {error}"),
            )
        }
    };
    let group = ProcessGroup(child.id().expect("new child has a process ID"));
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let mut terminate =
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(signal) => signal,
            Err(error) => {
                drop(group);
                let _ = child.wait().await;
                return Resolution::error(
                    FailureKind::Cancelled,
                    format!("cannot install cancellation handler: {error}"),
                );
            }
        };
    let operation = async {
        let (stdout, stderr, status) = tokio::try_join!(
            read_limited(stdout, MAX_MESSAGE_BYTES / 2),
            read_limited(stderr, 64 * 1024),
            child.wait(),
        )?;
        Ok::<_, std::io::Error>((stdout, stderr, status))
    };
    let result = tokio::select! {
        output = timeout(Duration::from_secs(seconds), operation) => match output {
            Ok(Ok((stdout, _, status))) if status.success() => match String::from_utf8(stdout) {
                Ok(value) => Resolution::Success { value },
                Err(_) => Resolution::error(FailureKind::Backend, "secret is not valid UTF-8; binary fields are not supported"),
            },
            Ok(Ok((_, stderr, status))) => {
                // Backend stderr can contain credentials. Only fixed classifications
                // may cross the socket, enter the failure cache, or reach the terminal.
                let detail = String::from_utf8_lossy(&stderr).to_ascii_lowercase();
                let hint = if detail.contains("authoriz") || detail.contains("sign in") || detail.contains("locked") {
                    "check 1Password authorization and the selected account"
                } else if detail.contains("not found") || detail.contains("could not find") {
                    "check the reference and selected account"
                } else {
                    "check 1Password availability, account, and reference"
                };
                Resolution::error(FailureKind::Backend, format!("op exited with {status}; {hint}; backend output withheld"))
            }
            Ok(Err(error)) => Resolution::error(FailureKind::Backend, format!("failed to read op output: {error}")),
            Err(_) => Resolution::error(FailureKind::Timeout, format!("op read timed out after {seconds}s; child terminated")),
        },
        response = read_message::<_, Response>(stream) => match response {
            Ok(Response::Resolution(result)) => result,
            _ => Resolution::error(FailureKind::Cancelled, "daemon disconnected during resolution; child terminated"),
        },
        _ = tokio::signal::ctrl_c() => Resolution::error(FailureKind::Cancelled, "interrupted; child terminated"),
        _ = terminate.recv() => Resolution::error(FailureKind::Cancelled, "terminated; child terminated"),
    };
    drop(group);
    let _ = child.wait().await;
    result
}

async fn read_limited(reader: impl AsyncRead + Unpin, limit: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "op output exceeded its size limit",
        ));
    }
    Ok(bytes)
}
