use std::collections::{BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::os::unix::process::CommandExt;
use std::process::Command;

use crate::client::Client;
use crate::identity::validate_reference;
use anyhow::{bail, Context, Result};

pub struct Environment {
    values: Vec<(OsString, OsString)>,
    selected: HashMap<OsString, String>,
}

impl Environment {
    pub fn prepare(mut values: Vec<(OsString, OsString)>, secrets: &[String]) -> Result<Self> {
        let mut selected = HashMap::new();
        if secrets.is_empty() {
            for (name, value) in &values {
                if let Some(value) = value.to_str().filter(|value| value.starts_with("op://")) {
                    validate_reference(value)?;
                    selected.insert(name.clone(), value.to_owned());
                }
            }
        } else {
            for secret in secrets {
                let (name, reference) = secret
                    .split_once('=')
                    .context("--secret requires NAME=op://vault/item/field")?;
                if name.is_empty()
                    || !name.bytes().enumerate().all(|(i, b)| {
                        b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit())
                    })
                {
                    bail!("--secret has an invalid environment variable name");
                }
                validate_reference(reference)?;
                if selected
                    .insert(OsString::from(name), reference.to_owned())
                    .is_some()
                {
                    bail!("duplicate --secret variable: {name}");
                }
            }
            values.retain(|(name, _)| !selected.contains_key(name));
        }
        Ok(Self { values, selected })
    }

    pub fn has_references(&self) -> bool {
        !self.selected.is_empty()
    }

    pub async fn resolve(mut self, client: &Client, account: Option<&str>) -> Result<Self> {
        let mut resolved = HashMap::new();
        let refs: BTreeSet<_> = self.selected.values().collect();
        // The daemon coordinates all clients. Stop on the first error rather than
        // issuing more authorization requests for a command that cannot start.
        for reference in refs {
            resolved.insert(reference.clone(), client.read(reference, account).await?);
        }
        self.values
            .retain(|(name, _)| !self.selected.contains_key(name));
        for (name, reference) in self.selected.drain() {
            let value = resolved
                .get(&reference)
                .context("missing resolved reference")?;
            if value.contains('\0') {
                bail!("a secret contains a NUL byte and cannot be an environment value");
            }
            self.values.push((name, OsString::from(value)));
        }
        Ok(self)
    }

    pub fn exec(&self, program: &OsStr, args: &[OsString]) -> Result<()> {
        let error = Command::new(program)
            .args(args)
            .env_clear()
            .envs(self.values.iter().cloned())
            .exec();
        bail!("exec failed: {error}")
    }
}
