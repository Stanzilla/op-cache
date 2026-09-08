use std::time::Duration;
use tokio::net::UnixStream;
use tokio::time::timeout;

use crate::{
    backend,
    config::Config,
    error::Error,
    identity::Identity,
    protocol::{
        self, read_message, write_message, CacheKey, CacheStats, DaemonInfo, Request, Resolution,
        Response,
    },
};

pub struct Client {
    pub config: Config,
}

impl Client {
    pub fn new(config: Config) -> Self {
        Self { config }
    }

    pub async fn session(&self, start: bool) -> Result<(UnixStream, DaemonInfo), Error> {
        if self
            .config
            .socket_path
            .parent()
            .is_some_and(|parent| parent.exists())
        {
            crate::runtime::validate_directory(&self.config)
                .map_err(|error| Error::InvalidInput(error.to_string()))?;
        }
        let connection = timeout(
            self.config.rpc_timeout(),
            UnixStream::connect(&self.config.socket_path),
        )
        .await
        .map_err(|_| Error::RpcTimeout("connect"))?;
        let mut stream = match connection {
            Ok(stream) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                if !start {
                    return Err(Error::NotRunning);
                }
                crate::spawn::ensure_daemon_running(&self.config).await?;
                timeout(
                    self.config.rpc_timeout(),
                    UnixStream::connect(&self.config.socket_path),
                )
                .await
                .map_err(|_| Error::RpcTimeout("connect"))??
            }
            Err(error) => return Err(error.into()),
        };
        if stream.peer_cred()?.uid() != unsafe { libc::geteuid() } {
            return Err(Error::Protocol("daemon is owned by another user".into()));
        }
        let exchange = async {
            write_message(
                &mut stream,
                &Request::Hello {
                    protocol: protocol::VERSION,
                },
            )
            .await?;
            read_message::<_, Response>(&mut stream).await
        };
        let hello = timeout(self.config.rpc_timeout(), exchange).await
            .map_err(|_| Error::RpcTimeout("handshake"))?
            .map_err(|_| Error::Protocol("endpoint did not complete the handshake; stop an older daemon with its matching binary before upgrading".into()))?;
        match hello {
            Response::Hello(info) if info.protocol == protocol::VERSION => Ok((stream, info)),
            Response::ProtocolError { message } => Err(Error::Protocol(message)),
            _ => Err(Error::Protocol(
                "incompatible daemon; an explicit restart is required".into(),
            )),
        }
    }

    pub async fn health(&self) -> Result<DaemonInfo, Error> {
        self.session(false).await.map(|(_, info)| info)
    }

    async fn control(&self, request: Request) -> Result<Response, Error> {
        let (mut stream, _) = self.session(false).await?;
        timeout(self.config.rpc_timeout(), async {
            write_message(&mut stream, &request).await?;
            read_message(&mut stream).await
        })
        .await
        .map_err(|_| Error::RpcTimeout("request"))?
        .map_err(Error::from)
    }

    pub async fn read(&self, reference: &str, account: Option<&str>) -> Result<String, Error> {
        let identity = Identity::current(&self.config, account)
            .map_err(|e| Error::InvalidInput(e.to_string()))?;
        let key = identity
            .key(reference)
            .map_err(|e| Error::InvalidInput(e.to_string()))?;
        self.resolve(key, &identity).await
    }

    async fn resolve(&self, key: CacheKey, identity: &Identity) -> Result<String, Error> {
        let (mut stream, info) = self.session(true).await?;
        timeout(
            self.config.rpc_timeout(),
            write_message(&mut stream, &Request::Resolve { key: key.clone() }),
        )
        .await
        .map_err(|_| Error::RpcTimeout("write"))??;
        let deadline = Duration::from_secs(
            info.queue_timeout_seconds
                + info.op_timeout_seconds
                + 5
                + self.config.rpc_timeout_seconds,
        );
        let response: Response = timeout(deadline, read_message(&mut stream))
            .await
            .map_err(|_| Error::RpcTimeout("resolution"))??;
        match response {
            Response::Resolution(result) => value(result),
            Response::ResolveRequired { lease_id } => {
                let resolution = backend::read(
                    identity,
                    &key.reference,
                    info.op_timeout_seconds,
                    &mut stream,
                )
                .await;
                let completion = timeout(self.config.rpc_timeout(), async {
                    write_message(
                        &mut stream,
                        &Request::Complete {
                            lease_id,
                            resolution: resolution.clone(),
                        },
                    )
                    .await?;
                    read_message::<_, Response>(&mut stream).await
                })
                .await;
                // Keep the actionable backend error even if cancellation also closed the socket.
                if matches!(resolution, Resolution::Error { .. }) {
                    return value(resolution);
                }
                match completion.map_err(|_| Error::RpcTimeout("completion"))?? {
                    Response::ResolutionCompleted => value(resolution),
                    Response::ProtocolError { message } => Err(Error::Protocol(message)),
                    Response::Resolution(result) => value(result),
                    _ => Err(Error::Protocol("unexpected completion response".into())),
                }
            }
            Response::ProtocolError { message } => Err(Error::Protocol(message)),
            _ => Err(Error::Protocol("unexpected response".into())),
        }
    }

    pub async fn refresh(&self, reference: &str, account: Option<&str>) -> Result<(), Error> {
        let identity = Identity::current(&self.config, account)
            .map_err(|e| Error::InvalidInput(e.to_string()))?;
        let key = identity
            .key(reference)
            .map_err(|e| Error::InvalidInput(e.to_string()))?;
        match self.control(Request::Invalidate { key: key.clone() }).await {
            Ok(Response::CacheCleared) | Err(Error::NotRunning) => {}
            Ok(_) => return Err(Error::Protocol("unexpected invalidation response".into())),
            Err(error) => return Err(error),
        }
        self.resolve(key, &identity).await.map(|_| ())
    }

    pub async fn stats(&self) -> Result<CacheStats, Error> {
        match self.control(Request::GetStats).await? {
            Response::Stats(stats) => Ok(stats),
            _ => Err(Error::Protocol("unexpected stats response".into())),
        }
    }

    pub async fn clear(&self) -> Result<(), Error> {
        match self.control(Request::ClearCache).await {
            Ok(Response::CacheCleared) | Err(Error::NotRunning) => Ok(()),
            Ok(_) => Err(Error::Protocol("unexpected clear response".into())),
            Err(error) => Err(error),
        }
    }

    pub async fn stop(&self) -> Result<(), Error> {
        match self.control(Request::Shutdown).await {
            Err(Error::NotRunning) => return Ok(()),
            Ok(Response::ShuttingDown) => {}
            Ok(_) => return Err(Error::Protocol("unexpected stop response".into())),
            Err(error) => return Err(error),
        }
        let deadline = tokio::time::Instant::now() + self.config.rpc_timeout();
        while tokio::time::Instant::now() < deadline {
            if !self.config.socket_path.exists() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err(Error::RpcTimeout("shutdown"))
    }
}

fn value(resolution: Resolution) -> Result<String, Error> {
    match resolution {
        Resolution::Success { value } => Ok(value),
        Resolution::Error { message, .. } => Err(Error::OpFailed(message)),
    }
}
