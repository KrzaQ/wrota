//! The config file: which servers to show and how.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

pub const EXAMPLE: &str = include_str!("../config.example.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    #[default]
    Columns,
    Rows,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub layout: Layout,
    #[serde(default = "default_min_column_width")]
    pub min_column_width: u16,
    #[serde(default = "default_timeout")]
    timeout: u64,
    #[serde(default, rename = "server")]
    pub servers: Vec<Server>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// The ssh destination. It is also the name on the screen.
    pub ssh: String,
    /// The hostname of this server, to recognise that `wr` runs on it.
    hostname: Option<String>,
    #[serde(default = "default_tmux")]
    pub tmux: String,
    /// True when `wr` runs on this server and needs no ssh.
    #[serde(skip)]
    pub local: bool,
}

fn default_min_column_width() -> u16 {
    28
}

fn default_timeout() -> u64 {
    8
}

fn default_tmux() -> String {
    "tmux".into()
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let host = gethostname::gethostname();
        Self::parse(&text, &host.to_string_lossy())
            .with_context(|| format!("in {}", path.display()))
    }

    fn parse(text: &str, this_host: &str) -> Result<Self> {
        let mut config: Self = toml::from_str(text)?;
        if config.servers.is_empty() {
            bail!("no [[server]] block");
        }
        if config.timeout == 0 {
            bail!("timeout must be at least 1");
        }
        for (i, server) in config.servers.iter().enumerate() {
            // ssh would read a leading dash as an option.
            if server.ssh.is_empty() || server.ssh.starts_with('-') {
                bail!("invalid ssh destination {:?}", server.ssh);
            }
            if config.servers[..i].iter().any(|s| s.ssh == server.ssh) {
                bail!("server {:?} is listed twice", server.ssh);
            }
        }
        for server in &mut config.servers {
            server.local = server.ssh == "localhost"
                || server
                    .hostname
                    .as_deref()
                    .is_some_and(|h| same_host(h, this_host));
        }
        Ok(config)
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout)
    }
}

/// Compares only the first label, because macOS adds `.local` to the hostname.
fn same_host(a: &str, b: &str) -> bool {
    let label = |h: &str| h.split('.').next().unwrap_or_default().to_lowercase();
    !label(a).is_empty() && label(a) == label(b)
}

pub fn default_path() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => std::env::home_dir()
            .context("cannot find the home directory")?
            .join(".config"),
    };
    Ok(base.join("wrota/config.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_is_valid() {
        let config = Config::parse(EXAMPLE, "somewhere").unwrap();
        assert_eq!(config.servers.len(), 2);
        assert_eq!(config.servers[0].tmux, "tmux");
        assert!(config.servers.iter().all(|s| !s.local));
    }

    #[test]
    fn recognises_the_local_machine() {
        let local = |text: &str, host: &str| Config::parse(text, host).unwrap().servers[0].local;
        let mac = "[[server]]\nssh = 'm'\nhostname = 'My-Mac'";
        assert!(local(mac, "my-mac.local"));
        assert!(!local(mac, "my-mac-2"));
        assert!(local("[[server]]\nssh = 'localhost'", "x"));
        assert!(!local("[[server]]\nssh = 'x'", "x"));
    }

    #[test]
    fn rejects_bad_configs() {
        for text in [
            "",
            "timeout = 0\n[[server]]\nssh = 'a'",
            "[[server]]\nssh = '-oProxyCommand=x'",
            "[[server]]\nssh = 'a'\n[[server]]\nssh = 'a'",
            "[[server]]\nssh = 'a'\nhostnam = 'typo'",
        ] {
            assert!(Config::parse(text, "x").is_err(), "{text}");
        }
    }
}
