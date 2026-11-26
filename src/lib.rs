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

    #[test]
    fn features_and_networks_match_bark() {
        assert!(!features().amountless_invoices);
        assert_eq!(wallet_network("bitcoin"), "mainnet");
        assert_eq!(wallet_network("signet"), "signet");
    }
}
