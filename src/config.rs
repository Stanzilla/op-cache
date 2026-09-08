use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub socket_path: PathBuf,
    pub ttl_seconds: u64,
    pub max_entries: u64,
    pub op_path: String,
    pub op_timeout_seconds: u64,
    pub rpc_timeout_seconds: u64,
    pub queue_timeout_seconds: u64,
    pub failure_retry_seconds: u64,
    pub max_concurrent_reads: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            socket_path: PathBuf::from(format!("/tmp/op-cache-{}/cache.sock", unsafe {
                libc::geteuid()
            })),
            ttl_seconds: 86400,
            max_entries: 1000,
            op_path: "op".into(),
            op_timeout_seconds: 60,
            rpc_timeout_seconds: 1,
            queue_timeout_seconds: 120,
            failure_retry_seconds: 3,
            max_concurrent_reads: 1,
        }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = Self::config_path()?;
        let explicit = std::env::var_os("OP_CACHE_CONFIG").is_some();
        let mut config: Self = match std::fs::read_to_string(&path) {
            Ok(contents) => serde_yaml::from_str(&contents)
                .with_context(|| format!("invalid configuration: {}", path.display()))?,
            Err(e) if !explicit && e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        if !config.socket_path.is_absolute() {
            config.socket_path = std::env::current_dir()?.join(&config.socket_path);
        }
        if config.socket_path.as_os_str().len() > 100 {
            bail!("socket_path is too long for a Unix socket (maximum 100 bytes)");
        }
        if config.socket_path.file_name().is_none() || config.op_path.is_empty() {
            bail!("socket_path must name a socket and op_path must not be empty");
        }
        if config.ttl_seconds == 0 || config.max_entries == 0 {
            bail!("ttl_seconds and max_entries must be greater than zero");
        }
        if !(1..=3600).contains(&config.op_timeout_seconds)
            || !(1..=30).contains(&config.rpc_timeout_seconds)
            || !(1..=3600).contains(&config.queue_timeout_seconds)
            || config.failure_retry_seconds > 60
            || !(1..=8).contains(&config.max_concurrent_reads)
        {
            bail!("invalid limits: op/queue timeout 1..3600, RPC timeout 1..30, failure retry 0..60, concurrent reads 1..8");
        }
        Ok(config)
    }

    pub fn config_path() -> Result<PathBuf> {
        if let Some(path) = std::env::var_os("OP_CACHE_CONFIG") {
            let path = PathBuf::from(path);
            return Ok(if path.is_absolute() {
                path
            } else {
                std::env::current_dir()?.join(path)
            });
        }
        directories::ProjectDirs::from("", "", "op-cache")
            .map(|dirs| dirs.config_dir().join("config.yaml"))
            .context("cannot locate the user configuration directory")
    }

    pub fn rpc_timeout(&self) -> Duration {
        Duration::from_secs(self.rpc_timeout_seconds)
    }

    pub fn pid_path(&self) -> PathBuf {
        self.socket_path.with_extension("pid")
    }

    pub fn log_path(&self) -> PathBuf {
        self.socket_path.with_extension("log")
    }
}
