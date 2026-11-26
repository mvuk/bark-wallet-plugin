//! `WalletProvider` over barkd.
//!
//! A Bark wallet holds Ark VTXOs and pays and receives Lightning through its
//! Ark server. This provider maps Mesh's `wallet.v1` rules onto barkd:
//!
//! - Amounts are whole sats. Bark invoices and payments have no millisats, so
//!   a sub-sat amount is refused rather than rounded.
//! - barkd quotes its Lightning fee before paying, so this wallet *can* bound
//!   fees and therefore refuses, unsubmitted, any payment whose amount plus
//!   fee exceeds the host's `max_total_msat`.
//! - The payment hash is the idempotency key: paying an invoice again reports
//!   the existing payment instead of paying twice.
//! - Incoming payments are read from barkd's receive records, outgoing ones
//!   from its history, where each Lightning movement carries its hash.

use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use mesh_llm_wallet::invoice::Invoice;
use mesh_llm_wallet::provider::{Balance, PayError, PaymentStatus, Transaction, WalletProvider};

use crate::args::Timing;
use crate::barkd::{
    ApiError, ApiErrorKind, BarkdApi, Movement, MovementStatus, ReceiveInfo, ReceiveState,
    SendState,
};
use crate::index::{InvoiceIndex, IssuedInvoice};

const INVOICE_DESCRIPTION: &str = "mesh-llm";
/// BOLT11 timestamps have one-second resolution.
const EXPIRY_TOLERANCE_MS: u64 = 2_000;
/// An unpaid issued invoice is reported failed only this long after expiry,
/// so a payment that arrived just in time has been recorded by barkd.
const EXPIRY_GRACE_MS: u64 = 60_000;
const MSAT_PER_SAT: u64 = 1_000;

pub struct BarkProvider {
    api: Arc<dyn BarkdApi>,
    index: Arc<InvoiceIndex>,
    timing: Timing,
}

/// barkd's RFC 3339 times as Unix milliseconds.
fn unix_ms(time: &str) -> Option<u64> {
    let parsed = chrono::DateTime::parse_from_rfc3339(time).ok()?;
    u64::try_from(parsed.timestamp_millis()).ok()
}

fn whole_sats(amount_msat: u64) -> Result<u64> {
    if !amount_msat.is_multiple_of(MSAT_PER_SAT) {
        bail!(
            "Bark pays and receives whole sats; {amount_msat} msat is not a whole number of sats"
        );
    }
    Ok(amount_msat / MSAT_PER_SAT)
}

impl BarkProvider {
    pub fn new(api: Arc<dyn BarkdApi>, index: Arc<InvoiceIndex>, timing: Timing) -> Self {
        Self { api, index, timing }
    }

    /// A Lightning movement from barkd's history as a wallet transaction.
    fn from_movement(movement: &Movement) -> Option<Transaction> {
        let inbound = movement.lightning_direction()?;
        let payment_hash = movement.payment_hash()?.to_owned();
        let status = match movement.status {
            MovementStatus::Pending => PaymentStatus::Pending,
            MovementStatus::Successful => PaymentStatus::Succeeded,
            MovementStatus::Failed | MovementStatus::Canceled => PaymentStatus::Failed,
        };
        let created_at_ms = unix_ms(&movement.time.created_at).unwrap_or(0);
        let settled_at_ms = (status != PaymentStatus::Pending).then(|| {
            movement
                .time
                .completed_at
                .as_deref()
                .and_then(unix_ms)
                .or_else(|| unix_ms(&movement.time.updated_at))
                .unwrap_or(created_at_ms)
        });
        Some(Transaction {
            id: format!("bark-movement-{}", movement.id),
            payment_hash: Some(payment_hash),
            inbound,
            amount_msat: movement
                .intended_balance_sat
                .unsigned_abs()
                .saturating_mul(MSAT_PER_SAT),
            fee_msat: movement.offchain_fee_sat.saturating_mul(MSAT_PER_SAT),
            status,
            claiming: false,
            status_msg: Some(format!("{:?}", movement.status).to_lowercase()),
            created_at_ms,
            settled_at_ms,
        })
    }

    /// barkd's receive record for an invoice this wallet issued.
    fn from_receive(
        receive: &ReceiveInfo,
        issued: Option<&IssuedInvoice>,
        now_ms: u64,
    ) -> Transaction {
        let expired = issued
            .is_some_and(|issued| issued.expires_at_ms.saturating_add(EXPIRY_GRACE_MS) < now_ms);
        let (status, claiming) = match receive.state {
            ReceiveState::Settled => (PaymentStatus::Succeeded, false),
            ReceiveState::AwaitingPayment if expired => (PaymentStatus::Failed, false),
            ReceiveState::AwaitingPayment | ReceiveState::Other => (PaymentStatus::Pending, false),
            // The HTLC is with this wallet and barkd is claiming it.
            ReceiveState::HtlcsReady
            | ReceiveState::PreimageRevealed
            | ReceiveState::Delivering => (PaymentStatus::Pending, true),
        };
        let created_at_ms = issued.map_or(now_ms, |issued| issued.created_at_ms);
        Transaction {
            id: receive.payment_hash.clone(),
            payment_hash: Some(receive.payment_hash.clone()),
            inbound: true,
            amount_msat: receive.amount_sat.saturating_mul(MSAT_PER_SAT),
            fee_msat: 0,
            status,
            claiming,
            status_msg: Some(format!("{:?}", receive.state).to_lowercase()),
            created_at_ms,
            settled_at_ms: match status {
                PaymentStatus::Pending => None,
                _ => Some(
                    receive
                        .settled_at
                        .as_deref()
                        .and_then(unix_ms)
                        .unwrap_or(now_ms),
                ),
            },
        }
    }

    /// An issued invoice barkd has no receive record for.
    fn unpaid(payment_hash: &str, issued: &IssuedInvoice, now_ms: u64) -> Transaction {
        let expired = issued.expires_at_ms.saturating_add(EXPIRY_GRACE_MS) < now_ms;
        Transaction {
            id: payment_hash.to_owned(),
            payment_hash: Some(payment_hash.to_owned()),
            inbound: true,
            amount_msat: issued.amount_msat.unwrap_or(0),
            fee_msat: 0,
            status: if expired {
                PaymentStatus::Failed
            } else {
                PaymentStatus::Pending
            },
            claiming: false,
            status_msg: Some(if expired { "expired" } else { "unpaid" }.into()),
            created_at_ms: issued.created_at_ms,
            settled_at_ms: None,
        }
    }

    /// An outgoing payment barkd is working on but has no history entry for yet.
    fn in_flight(payment_hash: &str, issued: Option<&IssuedInvoice>, now_ms: u64) -> Transaction {
        Transaction {
            id: payment_hash.to_owned(),
            payment_hash: Some(payment_hash.to_owned()),
            inbound: false,
            amount_msat: issued.and_then(|issued| issued.amount_msat).unwrap_or(0),
            fee_msat: 0,
            status: PaymentStatus::Pending,
            claiming: false,
            status_msg: Some("in flight".into()),
            created_at_ms: issued.map_or(now_ms, |issued| issued.created_at_ms),
            settled_at_ms: None,
        }
    }

    /// Ask barkd, the authoritative wallet, about a payment hash.
    async fn lookup_wallet(&self, payment_hash: &str) -> Result<Option<Transaction>, ApiError> {
        let now_ms = mesh_llm_wallet::now_ms();
        let issued = self.index.get(payment_hash);
        let outbound_only = issued.as_ref().is_some_and(|issued| !issued.inbound);

        if !outbound_only && let Some(receive) = self.api.receive(payment_hash).await? {
            return Ok(Some(Self::from_receive(&receive, issued.as_ref(), now_ms)));
        }
        if let Some(issued) = issued.as_ref().filter(|issued| issued.inbound) {
            return Ok(Some(Self::unpaid(payment_hash, issued, now_ms)));
        }
        let history = self.api.history().await?;
        if let Some(transaction) = history
            .iter()
            .filter(|movement| movement.payment_hash() == Some(payment_hash))
            .filter_map(Self::from_movement)
            .find(|transaction| !transaction.inbound)
        {
            return Ok(Some(transaction));
        }
        // No history yet. barkd's `unknown` is no evidence either way, but
        // any other send state means it is working on this payment.
        let send = self.api.send(payment_hash).await?;
        Ok((send.state != SendState::Unknown)
            .then(|| Self::in_flight(payment_hash, issued.as_ref(), now_ms)))
    }

    /// Wait until `settled` holds, re-checking whenever barkd reports wallet
    /// activity. Transport failures while waiting are retried; the caller owns
    /// the deadline.
    async fn wait_until(
        &self,
        payment_hash: &str,
        settled: impl Fn(&Transaction) -> bool,
    ) -> Result<Transaction> {
        // Take the cursor before the first lookup so nothing between the
        // lookup and the first long poll is missed.
        let mut since = Some(chrono::Utc::now().to_rfc3339());
        loop {
            match self.lookup_wallet(payment_hash).await {
                Ok(Some(payment)) if settled(&payment) => return Ok(payment),
                Ok(_) => {}
                Err(error) if error.kind == ApiErrorKind::Uncertain => {
                    tracing::debug!(target: "wallet_bark", %error, "lookup failed while waiting");
                    tokio::time::sleep(self.timing.retry_delay).await;
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
            match self.api.wait(since.as_deref()).await {
                Ok(notifications) => {
                    if notifications.last_pushed_at.is_some() {
                        since = notifications.last_pushed_at;
                    }
                }
                Err(error) => {
                    tracing::debug!(target: "wallet_bark", %error, "long poll failed while waiting");
                    tokio::time::sleep(self.timing.retry_delay).await;
                }
            }
        }
    }
}

#[async_trait]
impl WalletProvider for BarkProvider {
    async fn balance(&self) -> Result<Balance> {
        let balance = self.api.balance().await?;
        Ok(Balance {
            spendable_msat: balance.spendable_sat.saturating_mul(MSAT_PER_SAT),
        })
    }

    async fn transactions(&self, limit: usize) -> Result<Vec<Transaction>> {
        anyhow::ensure!(
            (1..=1000).contains(&limit),
            "transaction limit must be between 1 and 1000"
        );
        let mut transactions: Vec<Transaction> = self
            .api
            .history()
            .await?
            .iter()
            .filter_map(Self::from_movement)
            .collect();
        transactions.sort_by(|a, b| b.created_at_ms.cmp(&a.created_at_ms));
        transactions.truncate(limit);
        Ok(transactions)
    }

    async fn create_invoice(&self, amount_msat: Option<u64>, expiry_secs: u32) -> Result<Invoice> {
        let amount_msat = amount_msat
            .context("Bark invoices need an amount; amountless invoices are not supported")?;
        anyhow::ensure!(amount_msat > 0, "zero amount invoice is not supported");
        anyhow::ensure!(expiry_secs > 0, "invoice expiry must be positive");
        let amount_sat = whole_sats(amount_msat)?;
        let bolt11 = self
            .api
            .create_invoice(amount_sat, INVOICE_DESCRIPTION, expiry_secs)
            .await?;
        let invoice = Invoice::parse(&bolt11)?;
        let now_ms = mesh_llm_wallet::now_ms();
        let latest = now_ms
            .saturating_add(u64::from(expiry_secs) * 1000)
            .saturating_add(EXPIRY_TOLERANCE_MS);
        if invoice.expires_at_ms > latest {
            bail!("barkd ignored the requested invoice expiry of {expiry_secs}s");
        }
        if invoice.amount_msat != Some(amount_msat) {
            bail!("barkd created an invoice for a different amount");
        }
        self.index
            .insert(
                &invoice.payment_hash,
                IssuedInvoice {
                    created_at_ms: now_ms,
                    expires_at_ms: invoice.expires_at_ms,
                    amount_msat: Some(amount_msat),
                    inbound: true,
                },
                now_ms,
            )
            .context("record issued invoice")?;
        Ok(invoice)
    }

    async fn pay(
        &self,
        invoice: &Invoice,
        amount_msat: u64,
        max_total_msat: u64,
    ) -> Result<Transaction, PayError> {
        let now_ms = mesh_llm_wallet::now_ms();
        invoice
            .validate_payment(amount_msat, now_ms)
            .map_err(PayError::NotSubmitted)?;
        let amount_sat = whole_sats(amount_msat).map_err(PayError::NotSubmitted)?;
        if self
            .index
            .get(&invoice.payment_hash)
            .is_some_and(|entry| entry.inbound)
        {
            return Err(PayError::NotSubmitted(anyhow!(
                "cannot pay this wallet's own invoice"
            )));
        }
        // The payment hash is the idempotency key: report an existing payment
        // instead of paying again.
        match self.lookup_wallet(&invoice.payment_hash).await {
            Ok(Some(existing)) if existing.inbound => {
                return Err(PayError::NotSubmitted(anyhow!(
                    "cannot pay this wallet's own invoice"
                )));
            }
            Ok(Some(existing)) => return Ok(existing),
            Ok(None) => {}
            Err(error) => {
                return Err(PayError::NotSubmitted(anyhow!(
                    "payment lookup failed before submission: {error}"
                )));
            }
        }
        let fee_sat = self
            .api
            .lightning_pay_fee_sat(amount_sat)
            .await
            .map_err(|error| PayError::NotSubmitted(anyhow!("fee quote failed: {error}")))?;
        let total_msat = amount_msat.saturating_add(fee_sat.saturating_mul(MSAT_PER_SAT));
        if total_msat > max_total_msat {
            return Err(PayError::NotSubmitted(anyhow!(
                "Bark's Lightning fee for {amount_sat} sat is {fee_sat} sat, so the payment would \
                 cost {total_msat} msat; the authorized total is {max_total_msat} msat"
            )));
        }
        self.index
            .insert(
                &invoice.payment_hash,
                IssuedInvoice {
                    created_at_ms: now_ms,
                    expires_at_ms: invoice.expires_at_ms,
                    amount_msat: Some(amount_msat),
                    inbound: false,
                },
                now_ms,
            )
            .map_err(|error| PayError::NotSubmitted(anyhow!("record payment: {error}")))?;
        let amountless = invoice.amount_msat.is_none().then_some(amount_sat);
        match self.api.pay(&invoice.bolt11, amountless).await {
            Ok(()) => Ok(match self.lookup_wallet(&invoice.payment_hash).await {
                Ok(Some(payment)) => payment,
                // Submitted; barkd has not recorded it yet.
                _ => Self::in_flight(
                    &invoice.payment_hash,
                    self.index.get(&invoice.payment_hash).as_ref(),
                    now_ms,
                ),
            }),
            Err(error) => Err(match error.kind {
                ApiErrorKind::InvalidRequest | ApiErrorKind::Auth | ApiErrorKind::NotFound => {
                    PayError::NotSubmitted(anyhow!("barkd refused the payment: {error}"))
                }
                ApiErrorKind::Uncertain => PayError::Uncertain(anyhow!(
                    "payment outcome uncertain; reconcile by payment hash: {error}"
                )),
            }),
        }
    }

    async fn lookup(&self, payment_hash: &str) -> Result<Option<Transaction>> {
        Ok(self.lookup_wallet(payment_hash).await?)
    }

    async fn wait_for_payment(&self, payment_hash: &str) -> Result<Transaction> {
        self.wait_until(payment_hash, |payment| {
            payment.status != PaymentStatus::Pending
        })
        .await
    }

    async fn wait_for_arrival(&self, payment_hash: &str) -> Result<Transaction> {
        self.wait_until(payment_hash, |payment| {
            payment.status != PaymentStatus::Pending || payment.is_claiming()
        })
        .await
    }
}

#[cfg(test)]
#[path = "provider_tests.rs"]
mod tests;
