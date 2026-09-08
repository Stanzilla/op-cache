use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const VERSION: u32 = 2;
pub const MAX_MESSAGE_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, Hash, PartialEq, Eq)]
pub struct CacheKey {
    pub reference: String,
    pub account: Option<String>,
    pub namespace: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    Hello {
        protocol: u32,
    },
    Resolve {
        key: CacheKey,
    },
    Complete {
        lease_id: u64,
        resolution: Resolution,
    },
    Invalidate {
        key: CacheKey,
    },
    ClearCache,
    GetStats,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum FailureKind {
    Backend,
    Timeout,
    Cancelled,
    Invalidated,
    QueueTimeout,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Resolution {
    Success { value: String },
    Error { kind: FailureKind, message: String },
}

impl Resolution {
    pub fn error(kind: FailureKind, message: impl Into<String>) -> Self {
        Self::Error {
            kind,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonInfo {
    pub protocol: u32,
    pub version: String,
    pub build: String,
    pub pid: u32,
    pub op_timeout_seconds: u64,
    pub queue_timeout_seconds: u64,
    pub failure_retry_seconds: u64,
    pub max_concurrent_reads: usize,
    pub ttl_seconds: u64,
    pub max_entries: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Response {
    Hello(DaemonInfo),
    ResolveRequired { lease_id: u64 },
    Resolution(Resolution),
    ResolutionCompleted,
    ProtocolError { message: String },
    CacheCleared,
    Stats(CacheStats),
    ShuttingDown,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CacheStats {
    pub entries: u64,
    pub hits: u64,
    pub misses: u64,
    pub coalesced: u64,
    pub backend_calls: u64,
    pub failures: u64,
    pub timeouts: u64,
    pub cancellations: u64,
    pub cooldown_hits: u64,
    pub evictions: u64,
    pub expirations: u64,
    pub in_flight: usize,
    pub last_success_unix_seconds: Option<u64>,
    pub hit_rate: f64,
}

pub async fn write_message<W, T>(writer: &mut W, msg: &T) -> std::io::Result<()>
where
    W: AsyncWriteExt + Unpin,
    T: Serialize,
{
    let payload = rmp_serde::to_vec(msg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    if payload.len() > MAX_MESSAGE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "message too large",
        ));
    }
    writer
        .write_all(&(payload.len() as u32).to_be_bytes())
        .await?;
    writer.write_all(&payload).await?;
    writer.flush().await
}

pub async fn read_message<R, T>(reader: &mut R) -> std::io::Result<T>
where
    R: AsyncReadExt + Unpin,
    T: for<'de> Deserialize<'de>,
{
    let len = reader.read_u32().await? as usize;
    if len > MAX_MESSAGE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "message too large",
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    rmp_serde::from_slice(&payload)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}
