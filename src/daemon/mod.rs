pub mod cache;
pub mod server;

use anyhow::{Context, Result};
use tracing_subscriber::EnvFilter;

use crate::{
    config::Config,
    runtime::{prepare_directory, private_file, write_pid, FileLock},
};
use server::Server;

pub fn run_worker(config: Config) -> Result<()> {
    // This entry point runs before any threads or runtime are created. Keep only
    // configuration location variables even when invoked directly.
    for (name, _) in std::env::vars_os() {
        if name != "HOME" && name != "XDG_CONFIG_HOME" && name != "OP_CACHE_CONFIG" {
            std::env::remove_var(name);
        }
    }
    // The launcher already owns a new session/process group. The daemon keeps
    // that group so the client can kill all startup work after the launcher exits.
    // Fork before Tokio starts; the short-lived launcher is reaped by the client.
    match unsafe { libc::fork() } {
        -1 => Err(std::io::Error::last_os_error().into()),
        0 => run(config, false),
        _ => Ok(()),
    }
}

pub fn run_foreground(config: Config) -> Result<()> {
    run(config, true)
}

fn run(config: Config, foreground: bool) -> Result<()> {
    prepare_directory(&config)?;
    let _owner = FileLock::try_acquire(&config.socket_path.with_extension("daemon.lock"))?
        .context("daemon already listening (runtime lock is held)")?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let server = Server::bind(config.clone()).await?;
        // Metadata is published only after exclusive socket ownership is established.
        if foreground {
            tracing_subscriber::fmt()
                .with_env_filter(EnvFilter::new("op_cache=info"))
                .init();
        } else {
            let file = private_file(&config.log_path())?;
            // Append using the open descriptor without following a path again.
            use std::io::{Seek, SeekFrom};
            let mut file = file;
            file.seek(SeekFrom::End(0))?;
            tracing_subscriber::fmt()
                .with_writer(std::sync::Mutex::new(file))
                .with_env_filter(EnvFilter::new("op_cache=info"))
                .init();
        }
        write_pid(&config)?;
        tracing::info!(
            pid = std::process::id(),
            protocol = crate::protocol::VERSION,
            "daemon started"
        );
        server.run().await
    })
}
