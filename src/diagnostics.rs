use crate::{client::Client, config::Config, error::Error, identity, protocol};
use anyhow::Result;
use serde_json::json;

pub async fn doctor(client: &Client, as_json: bool) -> Result<()> {
    let health = client.health().await;
    let (state, daemon, code) = match health {
        Ok(info) => ("running", Some(info), None),
        Err(Error::NotRunning) => ("stopped", None, Some("not_running")),
        Err(error) => ("unhealthy", None, Some(error.code())),
    };
    let stats = if daemon.is_some() {
        client.stats().await.ok()
    } else {
        None
    };
    let config_path = Config::config_path()?;
    let op_executable = identity::executable(client.config.op_path.as_ref()).ok();
    let recorded_pid = std::fs::read_to_string(client.config.pid_path())
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok());
    let result = json!({
        "client_version": env!("CARGO_PKG_VERSION"),
        "client_build": env!("OP_CACHE_BUILD"),
        "protocol": protocol::VERSION,
        "config_path": config_path,
        "config_exists": config_path.exists(),
        "configuration": client.config,
        "op_executable": op_executable,
        "account_explicitly_configured": std::env::var_os("OP_ACCOUNT").is_some_and(|value| !value.is_empty()),
        "daemon_state": state,
        "error_code": code,
        "recorded_pid_matches": daemon.as_ref().map(|info| Some(info.pid) == recorded_pid),
        "daemon": daemon,
        "stats": stats,
        "legacy_socket_present": client.config.socket_path != std::path::Path::new("/tmp/op-cache.sock") && std::path::Path::new("/tmp/op-cache.sock").exists(),
    });
    if as_json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!(
            "op-cache {} ({}, protocol {})",
            env!("CARGO_PKG_VERSION"),
            env!("OP_CACHE_BUILD"),
            protocol::VERSION
        );
        println!("Daemon: {state}");
        println!(
            "Config: {} ({})",
            config_path.display(),
            if config_path.exists() {
                "loaded"
            } else {
                "defaults"
            }
        );
        println!("Socket: {}", client.config.socket_path.display());
        println!(
            "Read timeout: {}s; cold-read concurrency: {}",
            client.config.op_timeout_seconds, client.config.max_concurrent_reads
        );
        if let Some(code) = code {
            println!("Health code: {code}");
        }
        if result["legacy_socket_present"] == true {
            println!(
                "Legacy socket exists; use the old binary to stop that daemon before removing it."
            );
        }
        if result["recorded_pid_matches"] == false {
            println!("PID metadata is stale; status and stop use the socket's protocol identity.");
        }
    }
    Ok(())
}
