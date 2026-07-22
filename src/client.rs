use std::time::Duration;

use tokio::net::UnixStream;
use tokio::process::Command;

use crate::config::Config;
use crate::error::Error;
use crate::protocol::{read_message, write_message, CacheStats, Request, Resolution, Response};
use crate::spawn::ensure_daemon_running;

pub struct Client {
    config: Config,
}

impl Client {
    pub fn new(config: Config) -> Self {
        Self { config }
    }

    async fn connect(&self) -> Result<UnixStream, Error> {
        UnixStream::connect(&self.config.socket_path)
            .await
            .map_err(Error::ConnectionFailed)
    }

    async fn send_request(&self, request: Request) -> Result<Response, Error> {
        let mut stream = self.connect().await?;
        write_message(&mut stream, &request).await?;
        let response: Response = read_message(&mut stream).await?;
        Ok(response)
    }

    /// Resolve the effective account: explicit flag wins, then OP_ACCOUNT env var.
    fn effective_account(explicit: Option<&str>) -> Option<String> {
        if let Some(acct) = explicit {
            return Some(acct.to_string());
        }
        std::env::var("OP_ACCOUNT").ok().filter(|v| !v.is_empty())
    }

    /// Read a secret. The daemon serves cached values and single-flights
    /// concurrent misses for the same key into one `op read` invocation.
    pub async fn read(&self, reference: &str, account: Option<&str>) -> Result<String, Error> {
        if !reference.starts_with("op://") {
            return Err(Error::InvalidReference(format!(
                "reference must start with 'op://': {}",
                reference
            )));
        }

        ensure_daemon_running(&self.config)?;

        let account = Self::effective_account(account);
        let response = self
            .send_request(Request::Resolve {
                reference: reference.to_string(),
                account: account.clone(),
            })
            .await?;

        match response {
            Response::Resolved { value } => Ok(value),
            Response::ResolveRequired { lease_id } => {
                self.resolve_and_complete(reference, account, lease_id)
                    .await
            }
            Response::ResolveError { message } => Err(Error::OpFailed(message)),
            Response::ProtocolError { message } => Err(Error::Protocol(message)),
            _ => Err(Error::Protocol("unexpected response".to_string())),
        }
    }

    async fn resolve_and_complete(
        &self,
        reference: &str,
        account: Option<String>,
        lease_id: u64,
    ) -> Result<String, Error> {
        let resolution = match self.execute_op_read(reference, account.as_deref()).await {
            Ok(value) => Resolution::Success { value },
            Err(message) => Resolution::Error { message },
        };

        let response = self
            .send_request(Request::CompleteResolution {
                reference: reference.to_string(),
                account,
                lease_id,
                resolution: resolution.clone(),
            })
            .await?;

        match response {
            Response::ResolutionCompleted => match resolution {
                Resolution::Success { value } => Ok(value),
                Resolution::Error { message } => Err(Error::OpFailed(message)),
            },
            Response::ProtocolError { message } => Err(Error::Protocol(message)),
            _ => Err(Error::Protocol("unexpected response".to_string())),
        }
    }

    async fn execute_op_read(
        &self,
        reference: &str,
        account: Option<&str>,
    ) -> Result<String, String> {
        let timeout = Duration::from_secs(self.config.op_timeout_seconds);
        let mut cmd = Command::new(&self.config.op_path);
        cmd.arg("read").arg(reference);
        if let Some(acct) = account {
            cmd.arg("--account").arg(acct);
        }

        let output = tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| {
                format!(
                    "op read timed out after {}s for {}",
                    self.config.op_timeout_seconds, reference
                )
            })?
            .map_err(|e| format!("failed to execute op: {}", e))?;

        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout)
                .trim_end()
                .to_string())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
        }
    }

    /// Get cache statistics
    pub async fn stats(&self) -> Result<CacheStats, Error> {
        ensure_daemon_running(&self.config)?;

        let response = self.send_request(Request::GetStats).await?;
        match response {
            Response::Stats(stats) => Ok(stats),
            _ => Err(Error::Protocol("unexpected response".to_string())),
        }
    }

    /// Clear the cache
    pub async fn clear(&self) -> Result<(), Error> {
        ensure_daemon_running(&self.config)?;

        let response = self.send_request(Request::ClearCache).await?;
        match response {
            Response::CacheCleared => Ok(()),
            _ => Err(Error::Protocol("unexpected response".to_string())),
        }
    }

    /// Stop the daemon
    pub async fn stop(&self) -> Result<(), Error> {
        let response = self.send_request(Request::Shutdown).await?;
        match response {
            Response::ShuttingDown => Ok(()),
            _ => Err(Error::Protocol("unexpected response".to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_account_explicit_wins() {
        std::env::set_var("OP_ACCOUNT", "env.1password.com");
        let result = Client::effective_account(Some("explicit.1password.com"));
        std::env::remove_var("OP_ACCOUNT");
        assert_eq!(result.as_deref(), Some("explicit.1password.com"));
    }

    #[test]
    fn effective_account_falls_back_to_env() {
        std::env::set_var("OP_ACCOUNT", "env.1password.com");
        let result = Client::effective_account(None);
        std::env::remove_var("OP_ACCOUNT");
        assert_eq!(result.as_deref(), Some("env.1password.com"));
    }

    #[test]
    fn effective_account_none_when_unset() {
        std::env::remove_var("OP_ACCOUNT");
        let result = Client::effective_account(None);
        assert_eq!(result, None);
    }

    #[test]
    fn effective_account_ignores_empty_env() {
        std::env::set_var("OP_ACCOUNT", "");
        let result = Client::effective_account(None);
        std::env::remove_var("OP_ACCOUNT");
        assert_eq!(result, None);
    }
}
