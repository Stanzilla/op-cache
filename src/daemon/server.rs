use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tracing::{debug, error, info};

use crate::config::Config;
use crate::error::Error;
use crate::protocol::{read_message, write_message, Request, Resolution, Response};

use super::cache::{Cache, ResolveAction};

const RESOLUTION_GRACE_PERIOD: Duration = Duration::from_secs(5);

pub struct Server {
    config: Arc<Config>,
    cache: Arc<Cache>,
}

impl Server {
    pub fn new(config: Config) -> Self {
        let cache = Arc::new(Cache::new(config.max_entries, config.ttl_seconds));

        Self {
            config: Arc::new(config),
            cache,
        }
    }

    pub async fn run(&self) -> Result<(), Error> {
        if self.config.socket_path.exists() {
            if std::os::unix::net::UnixStream::connect(&self.config.socket_path).is_ok() {
                return Err(Error::Internal(format!(
                    "daemon already listening on {:?}",
                    self.config.socket_path
                )));
            }
            std::fs::remove_file(&self.config.socket_path)
                .map_err(|e| Error::Internal(format!("failed to remove stale socket: {}", e)))?;
        }

        // Set restrictive umask before binding to avoid permission race window
        let old_umask = unsafe { libc::umask(0o177) };
        let bind_result = UnixListener::bind(&self.config.socket_path);
        unsafe { libc::umask(old_umask) }; // Restore umask

        let listener =
            bind_result.map_err(|e| Error::Internal(format!("failed to bind socket: {}", e)))?;

        // Verify permissions (belt and suspenders)
        if let Err(e) = std::fs::set_permissions(
            &self.config.socket_path,
            std::fs::Permissions::from_mode(0o600),
        ) {
            let _ = std::fs::remove_file(&self.config.socket_path);
            return Err(Error::Internal(format!(
                "failed to set socket permissions: {}",
                e
            )));
        }

        info!("daemon listening on {:?}", self.config.socket_path);

        // Setup shutdown signal
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let shutdown_tx = Arc::new(shutdown_tx);

        loop {
            tokio::select! {
                result = listener.accept() => {
                    match result {
                        Ok((stream, _addr)) => {
                            let cache = Arc::clone(&self.cache);
                            let config = Arc::clone(&self.config);
                            let mut conn_shutdown_rx = shutdown_rx.clone();
                            let conn_shutdown_tx = Arc::clone(&shutdown_tx);

                            tokio::spawn(async move {
                                if let Err(e) = handle_connection(
                                    stream,
                                    cache,
                                    config,
                                    &mut conn_shutdown_rx,
                                    conn_shutdown_tx,
                                ).await {
                                    debug!("connection error: {}", e);
                                }
                            });
                        }
                        Err(e) => {
                            error!("accept error: {}", e);
                        }
                    }
                }
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        info!("shutdown signal received");
                        break;
                    }
                }
                _ = tokio::signal::ctrl_c() => {
                    info!("ctrl-c received, shutting down");
                    let _ = shutdown_tx.send(true);
                    break;
                }
            }
        }

        // Cleanup socket
        let _ = std::fs::remove_file(&self.config.socket_path);
        let _ = std::fs::remove_file(self.config.pid_path());

        Ok(())
    }
}

async fn handle_connection(
    mut stream: UnixStream,
    cache: Arc<Cache>,
    config: Arc<Config>,
    shutdown_rx: &mut watch::Receiver<bool>,
    shutdown_tx: Arc<watch::Sender<bool>>,
) -> Result<(), Error> {
    loop {
        tokio::select! {
            result = read_message::<_, Request>(&mut stream) => {
                let request = match result {
                    Ok(req) => req,
                    Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                        return Ok(());
                    }
                    Err(e) => {
                        return Err(Error::Protocol(e.to_string()));
                    }
                };

                debug!("received {} request", request_name(&request));

                let response = handle_request(request, &cache, &config).await;
                let is_shutdown = matches!(response, Response::ShuttingDown);

                write_message(&mut stream, &response).await?;

                if is_shutdown {
                    info!("shutdown request received, signaling main loop");
                    let _ = shutdown_tx.send(true);
                    return Ok(());
                }
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    return Ok(());
                }
            }
        }
    }
}

fn request_name(request: &Request) -> &'static str {
    match request {
        Request::Resolve { .. } => "resolve",
        Request::CompleteResolution { .. } => "complete-resolution",
        Request::Ping => "ping",
        Request::ClearCache => "clear-cache",
        Request::GetStats => "get-stats",
        Request::Shutdown => "shutdown",
    }
}

async fn handle_request(request: Request, cache: &Cache, config: &Config) -> Response {
    match request {
        Request::Resolve { reference, account } => {
            if !reference.starts_with("op://") {
                return Response::ResolveError {
                    message: format!("reference must start with 'op://': {}", reference),
                };
            }

            let key = cache_key(&reference, account.as_deref());
            let timeout = Duration::from_secs(config.op_timeout_seconds)
                .saturating_add(RESOLUTION_GRACE_PERIOD);

            match cache.begin_resolve(&key, timeout).await {
                ResolveAction::Resolved(value) => Response::Resolved { value },
                ResolveAction::ResolveRequired { lease_id } => {
                    Response::ResolveRequired { lease_id }
                }
                ResolveAction::Wait {
                    lease_id,
                    result_rx,
                } => {
                    match cache
                        .wait_for_resolution(&key, lease_id, result_rx, timeout)
                        .await
                    {
                        Resolution::Success { value } => Response::Resolved { value },
                        Resolution::Error { message } => Response::ResolveError { message },
                    }
                }
            }
        }
        Request::CompleteResolution {
            reference,
            account,
            lease_id,
            resolution,
        } => {
            let key = cache_key(&reference, account.as_deref());
            if cache.complete_resolution(&key, lease_id, resolution).await {
                Response::ResolutionCompleted
            } else {
                Response::ProtocolError {
                    message: "resolution lease is no longer active".to_string(),
                }
            }
        }
        Request::Ping => Response::Pong,
        Request::ClearCache => {
            cache.clear();
            Response::CacheCleared
        }
        Request::GetStats => Response::Stats(cache.stats()),
        Request::Shutdown => Response::ShuttingDown,
    }
}

fn cache_key(reference: &str, account: Option<&str>) -> String {
    match account {
        Some(acct) => format!("{}\0{}", acct, reference),
        None => reference.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_without_account() {
        assert_eq!(
            cache_key("op://vault/item/field", None),
            "op://vault/item/field"
        );
    }

    #[test]
    fn cache_key_with_account() {
        assert_eq!(
            cache_key("op://vault/item/field", Some("my.1password.com")),
            "my.1password.com\0op://vault/item/field"
        );
    }

    #[test]
    fn cache_key_different_accounts_differ() {
        assert_ne!(
            cache_key("op://vault/item/field", Some("a.1password.com")),
            cache_key("op://vault/item/field", Some("b.1password.com"))
        );
    }

    #[test]
    fn cache_key_account_vs_none_differ() {
        assert_ne!(
            cache_key("op://vault/item/field", Some("my.1password.com")),
            cache_key("op://vault/item/field", None)
        );
    }
}
