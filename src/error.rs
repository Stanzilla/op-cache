use thiserror::Error;

#[derive(Error, Debug)]
pub enum Error {
    #[error("daemon is not running")]
    NotRunning,
    #[error("failed to connect to daemon: {0}")]
    ConnectionFailed(#[from] std::io::Error),
    #[error("failed to start daemon: {0}")]
    SpawnFailed(String),
    #[error("daemon startup exceeded its deadline")]
    DaemonStartTimeout,
    #[error("daemon {0} exceeded its deadline")]
    RpcTimeout(&'static str),
    #[error("op command failed: {0}")]
    OpFailed(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("{0}")]
    InvalidInput(String),
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotRunning => "not_running",
            Self::ConnectionFailed(_) => "connection_failed",
            Self::SpawnFailed(_) => "spawn_failed",
            Self::DaemonStartTimeout => "startup_timeout",
            Self::RpcTimeout(_) => "rpc_timeout",
            Self::OpFailed(_) => "backend_failed",
            Self::Protocol(_) => "protocol_mismatch",
            Self::InvalidInput(_) => "invalid_input",
        }
    }
}
