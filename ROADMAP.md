# Roadmap

One plugin, one barkd, two ways to pay.

```
            bark-wallet (one plugin, one barkd)
            ├── wallet.v1     → behind pay-lightning: pays and is paid by any Lightning wallet plugin
            └── pay.ark.v1    → Bark ↔ Bark by Ark transfer
```

## Phase 1: Lightning side (`wallet.v1`)

Bark as a wallet behind mesh-llm's `pay-lightning`, interoperable with every other wallet plugin.

- [x] barkd REST client (balance, invoices, Lightning pay, receive/send lookups, history, long-poll
      notifications)
- [x] `wallet.v1` provider: whole sats, fee checked before paying, idempotent pay by payment hash,
      receive "claiming" signal, durable index of issued and paid invoices
- [x] 39 tests: provider rules against a scripted barkd, HTTP transport against an in-process fake barkd, open/identity, invoice index, args, host install and protocol
- [ ] Two-node run on signet against a live barkd on each node (needs `pay-lightning` to accept test
      networks)
- [ ] Upstream to `ln-payments-plugin`: a test-network setting, and a fee allowance that covers an Ark
      server's minimum Lightning send fee (today max(3 sat, 1%) per payment)
- [ ] Release workflow for macOS, Linux and Windows archives; first tagged release

## Phase 2: Ark side (`pay.ark.v1`)

An Ark-native payment channel in the same plugin, so two Bark nodes pay each other by Ark transfer
instead of Lightning: no Lightning fee, whole sats, about 1–2 s per payment on signet.

- [ ] Design issue on `Mesh-LLM/mesh-llm` with a one-page `pay.ark.v1` spec
- [ ] Charge = a fresh Ark address and amount from the seller; pay = Ark transfer from the buyer;
      receipt = the seller's barkd history shows the transfer on that address
- [ ] Reuse the rail-neutral parts of `pay-lightning` (hooks, tickets, pricing, metering, budgets)
- [ ] Confirm one plugin can serve `wallet.v1` and its own payment channel together; otherwise ship a
      second binary from this repo
- [ ] Price one model on both channels: Bark buyers pay by Ark, everyone else by Lightning
- [ ] Open questions for the spec: refreshing tiny received VTXOs, address-index use on unpaid charges,
      idempotency before barkd returns a movement id
