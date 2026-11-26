//! A Bark (Ark) wallet as an external mesh-llm plugin.
//!
//! Phase 1 is the Lightning side: the `wallet.v1` capability, so a Bark wallet
//! can pay and be paid for inference behind mesh-llm's `pay-lightning` engine,
//! interoperating with every Lightning wallet plugin. Phase 2 adds an
//! Ark-native payment channel to the same plugin (see `ROADMAP.md`).
//!
//! The wallet itself runs in barkd; this plugin reaches it over barkd's REST
//! API on localhost and never holds keys. It takes its configuration as the
//! `args` of its `[[plugin]]` stanza; see [`args::PluginArgs`].

mod args;
mod barkd;
mod index;
mod provider;
#[cfg(test)]
mod test_server;

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use mesh_llm_plugin::PluginRuntime;
use mesh_llm_wallet::backend::{OpenedWallet, WalletBackend};
use mesh_llm_wallet::contract::{WalletFeatures, WalletIdentity};
use mesh_llm_wallet::plugin_server::wallet_plugin;

use crate::args::PluginArgs;
use crate::barkd::{BarkdApi, HttpBarkd};
use crate::index::InvoiceIndex;
use crate::provider::BarkProvider;

/// Plugin name the host installs this implementation under.
pub const PLUGIN_NAME: &str = "bark-wallet";
const VERSION: &str = env!("CARGO_PKG_VERSION");

struct BarkBackend {
    args: PluginArgs,
}

fn features() -> WalletFeatures {
    WalletFeatures {
        // barkd invoices always carry an amount.
        amountless_invoices: false,
    }
}

/// barkd names networks as rust-bitcoin does; `wallet.v1` says `mainnet`.
fn wallet_network(barkd_network: &str) -> String {
    match barkd_network {
        "bitcoin" => "mainnet".into(),
        other => other.into(),
    }
}

#[async_trait]
impl WalletBackend for BarkBackend {
    fn provider_name(&self) -> &'static str {
        "bark"
    }

    async fn open(&self, directory: &Path) -> Result<OpenedWallet> {
        let timing = self.args.timing();
        let connection = self.args.connection()?;
        let api: Arc<dyn BarkdApi> = Arc::new(HttpBarkd::new(
            &connection.barkd_url,
            connection.token,
            timing.request_timeout,
            timing.pay_timeout,
            timing.long_poll,
        )?);
        let Some(fingerprint) = api.fingerprint().await.context("barkd GET /wallet")? else {
            bail!(
                "barkd at {} has no wallet; create one with `bark create` first",
                connection.barkd_url
            );
        };
        let network = api.network().await.context("barkd GET /wallet/ark-info")?;
        let index = Arc::new(InvoiceIndex::open(directory)?);
        Ok(OpenedWallet {
            identity: WalletIdentity {
                wallet_id: fingerprint,
                provider: "bark".into(),
                network: wallet_network(&network),
            },
            provider: Arc::new(BarkProvider::new(api, index, timing)),
            created: false,
            features: features(),
        })
    }
}

/// Serve the `wallet.v1` capability on the host-supplied plugin endpoint until
/// the host closes the connection. `name` is the plugin name the host launched
/// this process under and `args` its `[[plugin]]` stanza's `args`.
pub async fn run_plugin(name: String, args: Vec<String>) -> Result<()> {
    let backend = BarkBackend {
        args: PluginArgs::parse_from_args(args)?,
    };
    PluginRuntime::run(wallet_plugin(name, VERSION, backend)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use mesh_llm_plugin::Plugin;

    #[test]
    fn manifest_declares_the_wallet_capability() {
        let args = PluginArgs::parse_from_args(
            [
                "--barkd-url",
                "http://127.0.0.1:3000",
                "--token-file",
                "/x/auth_token",
            ]
            .map(str::to_owned),
        )
        .unwrap();
        let plugin = wallet_plugin(PLUGIN_NAME, VERSION, BarkBackend { args });
        let manifest = plugin.manifest().unwrap();
        assert_eq!(manifest.capabilities, ["wallet.v1"]);
    }

    use crate::test_server::{Reply, serve};

    fn backend(url: &str, token_file: &Path) -> BarkBackend {
        BarkBackend {
            args: PluginArgs::parse_from_args([
                "--barkd-url".to_owned(),
                url.to_owned(),
                "--token-file".to_owned(),
                token_file.display().to_string(),
            ])
            .unwrap(),
        }
    }

    #[tokio::test]
    async fn open_pins_the_fingerprint_and_reports_the_network() {
        let server = serve(vec![
            Reply::json(200, serde_json::json!({"fingerprint": "3828e3f7"})),
            Reply::json(
                200,
                serde_json::json!({"network": "bitcoin", "server_pubkey": "02"}),
            ),
        ])
        .await;
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("auth_token");
        std::fs::write(&token, "s3cret").unwrap();
        let opened = backend(&server.url, &token)
            .open(&dir.path().join("wallet"))
            .await
            .unwrap();
        assert_eq!(opened.identity.wallet_id, "3828e3f7");
        assert_eq!(opened.identity.provider, "bark");
        assert_eq!(opened.identity.network, "mainnet");
        assert!(!opened.created);
        assert!(!opened.features.amountless_invoices);
        let requests = server.requests();
        assert_eq!(requests[0].target, "/api/v1/wallet");
        assert_eq!(requests[1].target, "/api/v1/wallet/ark-info");
        assert!(
            requests
                .iter()
                .all(|request| request.authorization.as_deref() == Some("Bearer s3cret"))
        );
    }

    #[tokio::test]
    async fn open_without_a_wallet_says_how_to_make_one() {
        let server = serve(vec![Reply::json(
            200,
            serde_json::json!({"fingerprint": null}),
        )])
        .await;
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("auth_token");
        std::fs::write(&token, "s3cret").unwrap();
        let error = backend(&server.url, &token)
            .open(dir.path())
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("bark create"), "{error}");
        assert!(!error.contains("s3cret"), "{error}");
    }

    #[test]
    fn features_and_networks_match_bark() {
        assert!(!features().amountless_invoices);
        assert_eq!(wallet_network("bitcoin"), "mainnet");
        assert_eq!(wallet_network("signet"), "signet");
    }
}
