//! The `args` of a `bark-wallet` `[[plugin]]` stanza.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Parser;

#[derive(Debug, Parser)]
#[command(name = "bark-wallet", no_binary_name = true)]
pub struct PluginArgs {
    /// barkd's REST address, e.g. `http://127.0.0.1:3000`. barkd serves plain
    /// HTTP on localhost; keep it there.
    #[arg(long, value_name = "URL")]
    pub barkd_url: String,
    /// Absolute path to barkd's bearer token (`<barkd datadir>/auth_token`).
    /// It carries the wallet's spending authority, so it is never taken
    /// inline; keep the file at mode 0600.
    #[arg(long, value_name = "PATH")]
    pub token_file: PathBuf,
    /// Seconds to wait for a barkd response.
    #[arg(long, value_name = "SECS", value_parser = clap::value_parser!(u64).range(1..))]
    pub request_timeout_secs: Option<u64>,
    /// Seconds to wait for barkd to accept a Lightning payment before
    /// treating it as uncertain.
    #[arg(long, value_name = "SECS", value_parser = clap::value_parser!(u64).range(1..))]
    pub pay_timeout_secs: Option<u64>,
}

/// Validated connection details.
pub struct Connection {
    pub barkd_url: String,
    pub token: String,
}

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// Any single request other than a payment or a long poll.
    pub request_timeout: Duration,
    /// `POST /lightning/pay`. Past this the outcome is uncertain.
    pub pay_timeout: Duration,
    /// How long one `notifications/wait` long poll may block.
    pub long_poll: Duration,
    /// Pause after a failed lookup or long poll while waiting.
    pub retry_delay: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(30),
            pay_timeout: Duration::from_secs(120),
            long_poll: Duration::from_secs(30),
            retry_delay: Duration::from_secs(2),
        }
    }
}

impl PluginArgs {
    /// Parse the arguments after the executable name.
    pub fn parse_from_args(args: impl IntoIterator<Item = String>) -> Result<Self> {
        Self::try_parse_from(args)
            .map_err(|error| anyhow::anyhow!("invalid bark-wallet args: {error}"))
    }

    pub fn timing(&self) -> Timing {
        let defaults = Timing::default();
        Timing {
            request_timeout: self
                .request_timeout_secs
                .map_or(defaults.request_timeout, Duration::from_secs),
            pay_timeout: self
                .pay_timeout_secs
                .map_or(defaults.pay_timeout, Duration::from_secs),
            ..defaults
        }
    }

    /// Read the token. Errors never include its contents.
    pub fn connection(&self) -> Result<Connection> {
        let barkd_url = self.barkd_url.trim().trim_end_matches('/');
        if !(barkd_url.starts_with("http://") || barkd_url.starts_with("https://")) {
            bail!("bark-wallet `--barkd-url` must start with http:// or https://");
        }
        if !self.token_file.is_absolute() {
            bail!("bark-wallet `--token-file` must be an absolute path");
        }
        let token = read_token(&self.token_file)?;
        Ok(Connection {
            barkd_url: barkd_url.to_owned(),
            token,
        })
    }
}

fn read_token(path: &Path) -> Result<String> {
    let token = std::fs::read_to_string(path)
        .with_context(|| format!("read barkd token {}", path.display()))?
        .trim()
        .to_owned();
    if token.is_empty() {
        bail!("{} is empty", path.display());
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<PluginArgs> {
        PluginArgs::parse_from_args(args.iter().map(|arg| (*arg).to_owned()))
    }

    #[test]
    fn required_flags_are_named_and_unknown_flags_are_refused() {
        let missing = parse(&[]).unwrap_err().to_string();
        assert!(missing.contains("--barkd-url"), "{missing}");
        assert!(missing.contains("--token-file"), "{missing}");
        let every_flag = [
            "--barkd-url",
            "http://127.0.0.1:3000",
            "--token-file",
            "/x/auth_token",
            "--request-timeout-secs",
            "1",
            "--pay-timeout-secs",
            "1",
        ];
        let timing = parse(&every_flag).unwrap().timing();
        assert_eq!(timing.pay_timeout, Duration::from_secs(1));
        let mut inline = every_flag[..4].to_vec();
        inline.extend(["--token", "secret"]);
        assert!(parse(&inline).is_err(), "an inline token must be refused");
        let mut zero = every_flag.to_vec();
        zero[5] = "0";
        assert!(parse(&zero).is_err());
    }

    #[test]
    fn connection_reads_the_token_and_rejects_bad_values() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("auth_token");
        std::fs::write(&token, "abc123\n").unwrap();
        let plugin_args = |url: &str, token_file: &Path| PluginArgs {
            barkd_url: url.into(),
            token_file: token_file.into(),
            request_timeout_secs: None,
            pay_timeout_secs: None,
        };

        let connection = plugin_args("http://127.0.0.1:3000/", &token)
            .connection()
            .unwrap();
        assert_eq!(connection.barkd_url, "http://127.0.0.1:3000");
        assert_eq!(connection.token, "abc123");

        assert!(plugin_args("127.0.0.1:3000", &token).connection().is_err());
        assert!(
            plugin_args("http://127.0.0.1:3000", Path::new("auth_token"))
                .connection()
                .is_err()
        );
        let empty = dir.path().join("empty");
        std::fs::write(&empty, "\n").unwrap();
        let error = plugin_args("http://127.0.0.1:3000", &empty)
            .connection()
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("is empty"), "{error}");
    }
}
