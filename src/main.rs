mod backend;
mod cli;
mod client;
mod config;
mod daemon;
mod diagnostics;
mod error;
mod identity;
mod protocol;
mod run;
mod runtime;
mod spawn;

use anyhow::Result;
use clap::Parser;
use cli::{Cli, Command};
use client::Client;
use config::Config;

fn main() -> Result<()> {
    let command = Cli::parse().command;
    let config = Config::load()?;
    match command {
        Command::DaemonWorker => return daemon::run_worker(config),
        Command::DaemonForeground => return daemon::run_foreground(config),
        Command::Run {
            account,
            secrets,
            command,
        } => {
            let environment = run::Environment::prepare(std::env::vars_os().collect(), &secrets)?;
            let environment = if environment.has_references() {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(environment.resolve(&Client::new(config), account.as_deref()))?
            } else {
                environment
            };
            return environment.exec(&command[0], &command[1..]);
        }
        _ => {}
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let client = Client::new(config);
        match command {
            Command::Read { reference, account } => {
                print!("{}", client.read(&reference, account.as_deref()).await?)
            }
            Command::Refresh { reference, account } => {
                client.refresh(&reference, account.as_deref()).await?;
                println!("reference refreshed");
            }
            Command::Status => match client.health().await {
                Ok(info) => println!(
                    "daemon running (pid {}, version {}, protocol {})",
                    info.pid, info.version, info.protocol
                ),
                Err(error::Error::NotRunning) => println!("daemon not running"),
                Err(error) => return Err(error.into()),
            },
            Command::Doctor { json } => diagnostics::doctor(&client, json).await?,
            Command::Stats { json } => {
                let stats = client.stats().await?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&stats)?);
                } else {
                    println!("Cache Statistics:");
                    println!("  Entries: {}", stats.entries);
                    println!("  Hits:    {}", stats.hits);
                    println!("  Misses:  {}", stats.misses);
                    println!("  Hit Rate: {:.1}%", stats.hit_rate * 100.0);
                    println!(
                        "  Coalesced: {}; backend calls: {}; cooldown hits: {}",
                        stats.coalesced, stats.backend_calls, stats.cooldown_hits
                    );
                    println!(
                        "  Failures: {}; timeouts: {}; cancellations: {}",
                        stats.failures, stats.timeouts, stats.cancellations
                    );
                }
            }
            Command::Clear => {
                client.clear().await?;
                println!("cache cleared");
            }
            Command::Stop => {
                client.stop().await?;
                println!("daemon stopped (or already stopped)");
            }
            Command::Daemon => spawn::ensure_daemon_running(&client.config).await?,
            Command::Run { .. } | Command::DaemonForeground | Command::DaemonWorker => {
                unreachable!()
            }
        }
        Ok(())
    })
}
