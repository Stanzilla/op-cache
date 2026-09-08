use clap::{Parser, Subcommand};
use std::ffi::OsString;

#[derive(Parser)]
#[command(
    name = "op-cache",
    about = "A caching proxy for 1Password CLI secret reads",
    version
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Read a secret to stdout (stdout is secret data)
    Read {
        reference: String,
        #[arg(long)]
        account: Option<String>,
    },
    /// Read the daemon's actual health without starting it
    Status,
    /// Inspect configuration and health without reading secrets or starting a daemon
    Doctor {
        #[arg(long)]
        json: bool,
    },
    /// Show cache and backend counters without starting a daemon
    Stats {
        #[arg(long)]
        json: bool,
    },
    /// Invalidate all values and pending resolutions
    Clear,
    /// Refresh one reference without printing its value
    Refresh {
        reference: String,
        #[arg(long)]
        account: Option<String>,
    },
    /// Stop the daemon, even if its PID file is stale
    Stop,
    /// Execute a child with resolved secret references
    #[command(trailing_var_arg = true)]
    Run {
        #[arg(long)]
        account: Option<String>,
        /// Inject NAME=op://vault/item/field; repeat to select only the needed secrets
        #[arg(long = "secret", value_name = "NAME=REFERENCE")]
        secrets: Vec<String>,
        #[arg(required = true, num_args = 1..)]
        command: Vec<OsString>,
    },
    #[command(hide = true)]
    Daemon,
    #[command(hide = true)]
    DaemonForeground,
    #[command(hide = true)]
    DaemonWorker,
}
