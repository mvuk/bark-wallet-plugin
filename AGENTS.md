# Bark wallet plugin

Reuse the mesh-llm wallet.v1 contract; keep the backend in a reusable library and the binary thin. No host ledger or budget policy here. Never expose payment operations as MCP tools by default.

Use just for build/test/check/package/clean. Run the complete test suite and Clippy with warnings denied. Tests must not contact barkd, move funds, or read credentials. Live validation requires explicit authorization and isolated (signet/regtest) wallets. Preserve uncertainty after payment submission; never blindly retry a send.

Keep the invoice index in the host-supplied wallet directory durable: an invoice is recorded before it is returned, and a payment before it is submitted. Never accept barkd's token inline, log it, or include it in an error. Amounts are whole sats: refuse, never round. Do not push main or publish releases without human approval. Public repo: code only, no logs, test notes or wallet data.
