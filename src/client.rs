use tokio::net::UnixStream;

use crate::config::Config;
use crate::error::Error;
use crate::protocol::{read_message, write_message, CacheStats, Request, Response};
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

        let response = self
            .send_request(Request::Resolve {
                reference: reference.to_string(),
                account: Self::effective_account(account),
            })
            .await?;

        match response {
            Response::Resolved { value } => Ok(value),
            Response::ResolveError { message } => Err(Error::OpFailed(message)),
            _ => Err(Error::Protocol("unexpected response".to_string())),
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
