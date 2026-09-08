use anyhow::{bail, Context, Result};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio::time::timeout;

use super::cache::{wait_for_result, Cache, ResolveAction};
use crate::config::Config;
use crate::identity::validate_reference;
use crate::protocol::{
    self, read_message, write_message, CacheKey, DaemonInfo, FailureKind, Request, Resolution,
    Response,
};

pub struct Server {
    config: Config,
    cache: Arc<Cache>,
    listener: UnixListener,
}

impl Server {
    pub async fn bind(config: Config) -> Result<Self> {
        crate::runtime::remove_stale_socket(&config.socket_path).await?;
        // The enclosing directory is 0700 before bind; the socket is never public.
        let listener = UnixListener::bind(&config.socket_path)?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config.socket_path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Self {
            cache: Arc::new(Cache::new(&config)),
            config,
            listener,
        })
    }

    pub async fn run(self) -> Result<()> {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        loop {
            tokio::select! {
                result = self.listener.accept() => {
                    let (stream, _) = result?;
                    if !stream.peer_cred().is_ok_and(|credentials| credentials.uid() == unsafe { libc::geteuid() }) { continue; }
                    let cache = self.cache.clone();
                    let config = self.config.clone();
                    let shutdown = shutdown_tx.clone();
                    tokio::spawn(async move {
                        // Do not log requests, resolutions, or backend stderr.
                        if let Err(error) = connection(stream, cache, config, shutdown).await {
                            tracing::debug!(error = %error, "cache connection closed");
                        }
                    });
                }
                _ = shutdown_rx.changed() => break,
                _ = tokio::signal::ctrl_c() => break,
                _ = term.recv() => break,
            }
        }
        self.cache.invalidate(None).await;
        Ok(())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.config.socket_path);
        let _ = std::fs::remove_file(self.config.pid_path());
    }
}

async fn connection(
    mut stream: UnixStream,
    cache: Arc<Cache>,
    config: Config,
    shutdown: watch::Sender<bool>,
) -> Result<()> {
    let request: Request = timeout(config.rpc_timeout(), read_message(&mut stream)).await??;
    if !matches!(
        request,
        Request::Hello {
            protocol: protocol::VERSION
        }
    ) {
        timeout(
            config.rpc_timeout(),
            write_message(
                &mut stream,
                &Response::ProtocolError {
                    message: format!(
                        "protocol mismatch: daemon requires version {}",
                        protocol::VERSION
                    ),
                },
            ),
        )
        .await??;
        return Ok(());
    }
    let info = DaemonInfo {
        protocol: protocol::VERSION,
        version: env!("CARGO_PKG_VERSION").into(),
        build: env!("OP_CACHE_BUILD").into(),
        pid: std::process::id(),
        op_timeout_seconds: config.op_timeout_seconds,
        queue_timeout_seconds: config.queue_timeout_seconds,
        failure_retry_seconds: config.failure_retry_seconds,
        max_concurrent_reads: config.max_concurrent_reads,
        ttl_seconds: config.ttl_seconds,
        max_entries: config.max_entries,
    };
    timeout(
        config.rpc_timeout(),
        write_message(&mut stream, &Response::Hello(info)),
    )
    .await??;
    // One operation per connection. Hello alone is a read-only health check.
    let request: Request = timeout(config.rpc_timeout(), read_message(&mut stream)).await??;
    let response = match request {
        Request::Resolve { key } => {
            validate_key(&key)?;
            return resolve(&mut stream, &cache, &config, key).await;
        }
        Request::Invalidate { key } => {
            validate_key(&key)?;
            cache.invalidate(Some(&key)).await;
            Response::CacheCleared
        }
        Request::ClearCache => {
            cache.invalidate(None).await;
            Response::CacheCleared
        }
        Request::GetStats => Response::Stats(cache.stats().await),
        Request::Shutdown => Response::ShuttingDown,
        _ => Response::ProtocolError {
            message: "unexpected request".into(),
        },
    };
    timeout(config.rpc_timeout(), write_message(&mut stream, &response)).await??;
    if matches!(response, Response::ShuttingDown) {
        let _ = shutdown.send(true);
    }
    Ok(())
}

fn validate_key(key: &CacheKey) -> Result<()> {
    validate_reference(&key.reference)?;
    if key.namespace.len() != 64 || !key.namespace.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        bail!("invalid authentication namespace");
    }
    Ok(())
}

async fn resolve(
    stream: &mut UnixStream,
    cache: &Cache,
    config: &Config,
    key: CacheKey,
) -> Result<()> {
    let response = match cache.begin(&key).await {
        ResolveAction::Ready(result) => Response::Resolution(result),
        ResolveAction::Wait(receiver) => {
            let budget =
                Duration::from_secs(config.queue_timeout_seconds + config.op_timeout_seconds + 5);
            let result = tokio::select! {
                result = timeout(budget, wait_for_result(receiver)) => result?,
                _ = stream.read_u8() => return Ok(()),
            };
            Response::Resolution(result)
        }
        ResolveAction::Owner {
            lease_id,
            result_rx,
        } => {
            let result = own_resolution(stream, cache, config, &key, lease_id, result_rx).await;
            // Also runs after read/write errors and connection loss.
            cache.cancel(&key, lease_id).await;
            return result;
        }
    };
    timeout(config.rpc_timeout(), write_message(stream, &response)).await??;
    Ok(())
}

async fn own_resolution(
    stream: &mut UnixStream,
    cache: &Cache,
    config: &Config,
    key: &CacheKey,
    lease_id: u64,
    result_rx: watch::Receiver<Option<Resolution>>,
) -> Result<()> {
    let invalidation = wait_for_result(result_rx);
    tokio::pin!(invalidation);
    let permit = tokio::select! {
        permit = timeout(Duration::from_secs(config.queue_timeout_seconds), cache.backend_slots.acquire()) => permit,
        result = &mut invalidation => {
            timeout(config.rpc_timeout(), write_message(stream, &Response::Resolution(result))).await??;
            return Ok(());
        }
        _ = stream.read_u8() => return Ok(()),
    };
    let _permit = match permit {
        Ok(permit) => permit.context("backend queue closed")?,
        Err(_) => {
            let result = Resolution::error(
                FailureKind::QueueTimeout,
                "cold-read queue timed out; retry after active authorization completes",
            );
            cache.complete(key, lease_id, result.clone()).await;
            timeout(
                config.rpc_timeout(),
                write_message(stream, &Response::Resolution(result)),
            )
            .await??;
            return Ok(());
        }
    };
    // Invalidation may have won while the permit became available.
    if let Some(result) = invalidation.as_mut().now_or_never() {
        timeout(
            config.rpc_timeout(),
            write_message(stream, &Response::Resolution(result)),
        )
        .await??;
        return Ok(());
    }
    timeout(
        config.rpc_timeout(),
        write_message(stream, &Response::ResolveRequired { lease_id }),
    )
    .await??;
    cache.backend_started().await;
    let completion = tokio::select! {
        completion = timeout(Duration::from_secs(config.op_timeout_seconds + 5), read_message::<_, Request>(stream)) => completion,
        result = &mut invalidation => {
            timeout(config.rpc_timeout(), write_message(stream, &Response::Resolution(result))).await??;
            return Ok(());
        }
    };
    let resolution = match completion {
        Ok(Ok(Request::Complete {
            lease_id: completed,
            resolution,
        })) if completed == lease_id => resolution,
        Ok(Ok(_)) => bail!("invalid resolution completion"),
        Ok(Err(error)) => return Err(error.into()),
        Err(_) => Resolution::error(
            FailureKind::Timeout,
            "resolution owner exceeded its deadline",
        ),
    };
    let accepted = cache.complete(key, lease_id, resolution).await;
    let response = if accepted {
        Response::ResolutionCompleted
    } else {
        Response::ProtocolError {
            message: "resolution was invalidated".into(),
        }
    };
    timeout(config.rpc_timeout(), write_message(stream, &response)).await??;
    Ok(())
}

use futures::FutureExt;
