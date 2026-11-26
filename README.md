# Bark wallet plugin for mesh-llm

Use a [Bark](https://gitlab.com/ark-bitcoin/bark) (Ark) wallet to pay and get paid for inference in
[mesh-llm](https://github.com/Mesh-LLM/mesh-llm).

This plugin implements mesh-llm's `wallet.v1` capability on top of `barkd`, Bark's wallet daemon. It sits
behind mesh-llm's Lightning payment engine (`pay-lightning`) in the same slot as the NWC, Lexe and LDK
Server wallet plugins, so a Bark wallet buys and sells inference with any of them. Fund the wallet the
Bark way (Ark transfers, boarding, Lightning) and spend from the same balance in the mesh.

The wallet runs in barkd; the plugin reaches it over barkd's REST API on localhost and never holds keys.

> **Status:** Lightning payments in mesh-llm are supported now. **Ark payments inside the mesh are
> coming soon** (see [ROADMAP.md](ROADMAP.md)). Today Ark is how you fund the wallet and pay other Bark
> wallets directly; inside the mesh, the wallet pays and gets paid over Lightning. Early; works against
> barkd 0.9.

## Install

```sh
mesh-llm plugins install Mesh-LLM/ln-payments-plugin mvuk/bark-wallet-plugin
```

## Configure

Run barkd with a wallet (`bark create`, then `barkd`). Point the plugin at barkd's REST address and at
barkd's bearer token file, `<barkd datadir>/auth_token`. The token carries the wallet's spending
authority: keep it at mode 0600; it is never accepted inline.

```toml
[[plugin]]
name = "bark-wallet"
args = ["--barkd-url", "http://127.0.0.1:3000", "--token-file", "/home/me/.bark/auth_token"]
```

If another wallet plugin also runs, name this one in `pay-lightning`'s binding:

```toml
[[plugin]]
name = "pay-lightning"

[[plugin.operation_bindings]]
name = "wallet"
provider = "bark-wallet"
```

| Argument | Default | Meaning |
|---|---|---|
| `--barkd-url <URL>` | required | barkd's REST address (`http://…`) |
| `--token-file <PATH>` | required | Absolute path to barkd's `auth_token` |
| `--request-timeout-secs <SECS>` | 30 | How long to wait for barkd |
| `--pay-timeout-secs <SECS>` | 120 | How long to wait for barkd to accept a payment before treating it as uncertain |

## How it behaves

- **Identity:** the wallet's fingerprint; the network is the Ark server's (`bitcoin` is reported as
  `mainnet`).
- **Whole sats:** Bark invoices and payments have no millisats. Sub-sat amounts are refused, not rounded;
  price models in whole sats per token.
- **Invoices always carry an amount** (`amountless_invoices: false`).
- **Fees are checked before paying.** barkd quotes its Lightning fee, so a payment whose amount plus fee
  exceeds the payment engine's authorized total is refused unsubmitted, as `wallet.v1` requires.
- **Paying the same invoice twice reports the first payment.** The payment hash is the idempotency key.
- **Incoming payments** are read from barkd's receive records (with an early "claiming" signal once the
  HTLC is with the wallet); outgoing ones from barkd's history.

### Fees on small payments

An Ark server charges its own Lightning send fee. mesh-llm's payment engine authorizes a fee of
max(3 sat, 1%) per payment, so if the server's minimum send fee is higher, small payments are refused.
For example, with a 20 sat minimum send fee, payments under about 2,000 sat are refused. Options: raise
the engine's minimum payment and deposit (`mesh-llm plugins call pay-lightning control` with
`min_payment` / `admission_deposit`) so each payment is large enough, or use an Ark server with a lower
fee. The Ark-native side in [ROADMAP.md](ROADMAP.md) avoids Lightning fees between Bark wallets.

### Networks

mesh-llm's `pay-lightning` currently accepts only mainnet wallets, and this plugin reports the network
truthfully, so a signet or regtest barkd is refused by the engine until it allows test networks.

## Development

```sh
just check     # fmt, check, clippy -D warnings
just test      # unit tests against a scripted barkd, plus host install/protocol tests
just package   # dist/bark-wallet-v<version>-<target>.tar.gz
```

Tests never contact barkd, move funds or read credentials.

## License

Apache-2.0. Structure and host-integration tests adapted from Mesh-LLM's `ldk-server-wallet-plugin`
(Apache-2.0).
