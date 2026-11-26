# Bark wallet v0.1.0

First release of the Bark wallet plugin for mesh-llm: use a Bark (Ark) wallet to pay and get paid for
running AI models on other people's computers.

**Lightning today, Ark payments inside the mesh coming soon.** The plugin implements mesh-llm's
`wallet.v1` capability on top of `barkd` (0.9), so a Bark wallet works behind mesh-llm's Lightning
payment engine (`pay-lightning`) alongside the NWC, Lexe and LDK Server wallet plugins. Fund the wallet
the Bark way (Ark transfers, boarding, Lightning) and spend from the same balance in the mesh.

## Install

```sh
mesh-llm plugins install Mesh-LLM/ln-payments-plugin mvuk/bark-wallet-plugin
```

Then point it at barkd; see the README.

## Platforms

- macOS Apple Silicon (`aarch64-apple-darwin`)
- Linux x86_64 (`x86_64-unknown-linux-gnu`)

Other platforms will follow with a release workflow.

## Behaviour

- Talks to barkd's REST API on localhost; never holds keys. Wallet identity is the Bark fingerprint.
- Whole sats only; invoices always carry an amount.
- Checks barkd's Lightning fee before paying and refuses a payment above the engine's authorized total.
- Paying an invoice again reports the first payment (idempotent by payment hash).

## Known limitations

- Released `pay-lightning` accepts only mainnet wallets, so a signet or regtest barkd is refused.
- `pay-lightning` authorizes max(3 sat, 1%) in fees per payment. An Ark server's minimum Lightning send
  fee can be higher (20 sat on the public signet server), so small payments are refused unless the
  engine's minimum payment is raised.
- Ark payments between mesh nodes (`pay.ark.v1`) are planned; see ROADMAP.md.
