use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::protocol::CacheKey;

pub fn effective_account(explicit: Option<&str>, environment: Option<&str>) -> Option<String> {
    explicit
        .or(environment)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub fn executable(program: &OsStr) -> Result<PathBuf> {
    let path = Path::new(program);
    let candidates = if path.components().count() > 1 || path.is_absolute() {
        vec![path.to_path_buf()]
    } else {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|dir| dir.join(program))
            .collect()
    };
    candidates
        .into_iter()
        .find(|candidate| {
            candidate
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
        .map(|path| path.canonicalize())
        .transpose()?
        .context("executable not found on PATH")
}

pub fn validate_reference(reference: &str) -> Result<()> {
    let path = reference
        .strip_prefix("op://")
        .context("reference must start with op://")?;
    if path
        .split('?')
        .next()
        .unwrap_or_default()
        .split('/')
        .filter(|part| !part.is_empty())
        .count()
        < 3
        || reference.contains('\0')
        || reference.contains('\n')
        || reference.contains('\r')
    {
        bail!("reference must contain a vault, item, and field");
    }
    Ok(())
}

pub struct Identity {
    pub account: Option<String>,
    pub op_path: PathBuf,
    namespace: String,
}

impl Identity {
    pub fn current(config: &Config, explicit: Option<&str>) -> Result<Self> {
        let account_env = std::env::var("OP_ACCOUNT").ok();
        let account = effective_account(explicit, account_env.as_deref());
        let op_path = executable(OsStr::new(&config.op_path))?;
        let service = nonempty_env("OP_SERVICE_ACCOUNT_TOKEN");
        let connect_token = nonempty_env("OP_CONNECT_TOKEN");
        let connect_host = nonempty_env("OP_CONNECT_HOST");
        if connect_token.is_some() != connect_host.is_some() {
            bail!("OP_CONNECT_HOST and OP_CONNECT_TOKEN must be configured together");
        }
        if service.is_some() && connect_token.is_some() {
            bail!("choose one authentication mode: service account or Connect");
        }
        if account.is_some() && (service.is_some() || connect_token.is_some()) {
            bail!("--account/OP_ACCOUNT cannot be combined with service-account or Connect credentials");
        }
        let config_dir = nonempty_env("OP_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let home = directories::BaseDirs::new()
                    .map(|d| d.home_dir().to_path_buf())
                    .unwrap_or_default();
                let xdg = std::env::var_os("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join(".config"));
                [home.join(".op"), xdg.join("op"), xdg.join(".op")]
                    .into_iter()
                    .find(|dir| dir.join("config").exists())
                    .unwrap_or_else(|| xdg.join("op"))
            });
        let config_dir = if config_dir.is_absolute() {
            config_dir
        } else {
            std::env::current_dir()?.join(config_dir)
        };
        let config_dir = config_dir.canonicalize().unwrap_or(config_dir);
        let mut hasher = Sha256::new();
        hash_field(&mut hasher, op_path.as_os_str().as_bytes());
        hash_field(&mut hasher, config_dir.as_os_str().as_bytes());
        // Length-prefixed fields avoid collisions between different credential tuples.
        for value in [&service, &connect_host, &connect_token] {
            hash_field(&mut hasher, value.as_deref().unwrap_or_default().as_bytes());
        }
        let mut sessions: Vec<_> = std::env::vars_os()
            .filter(|(key, _)| key.as_bytes().starts_with(b"OP_SESSION_"))
            .collect();
        sessions.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, value) in sessions {
            hash_field(&mut hasher, key.as_bytes());
            hash_field(&mut hasher, value.as_bytes());
        }
        hash_field(
            &mut hasher,
            std::env::var_os("OP_BIOMETRIC_UNLOCK_ENABLED")
                .as_deref()
                .unwrap_or_default()
                .as_bytes(),
        );
        if account.is_none() && service.is_none() && connect_token.is_none() {
            // The default desktop/CLI account can change without the reference changing.
            match std::fs::read(config_dir.join("config")) {
                Ok(contents) => {
                    let configuration: serde_json::Value = serde_json::from_slice(&contents)
                        .context("cannot parse the 1Password account configuration")?;
                    let selected = (
                        &configuration["latest_signin"],
                        &configuration["system_auth_latest_signin"],
                    );
                    hash_field(&mut hasher, &serde_json::to_vec(&selected)?);
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    hash_field(&mut hasher, b"no-account-config")
                }
                Err(e) => {
                    return Err(e).context("cannot determine the active 1Password account context")
                }
            }
        }
        Ok(Self {
            account,
            op_path,
            namespace: hasher
                .finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        })
    }

    pub fn key(&self, reference: &str) -> Result<CacheKey> {
        validate_reference(reference)?;
        Ok(CacheKey {
            reference: reference.to_owned(),
            account: self.account.clone(),
            namespace: self.namespace.clone(),
        })
    }
}

fn nonempty_env(name: &str) -> Option<OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

fn hash_field(hasher: &mut Sha256, value: &[u8]) {
    hasher.update((value.len() as u64).to_be_bytes());
    hasher.update(value);
}
