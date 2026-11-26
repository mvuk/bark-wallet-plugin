//! The provider against a scripted barkd, so every money-moving rule is
//! checked without a wallet or network.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use bitcoin::secp256k1::{Secp256k1, SecretKey};
use lightning_invoice::{Currency, InvoiceBuilder, PaymentHash, PaymentSecret};

use super::*;
use crate::barkd::{
    ApiResult, MovementSubsystem, MovementTime, Notifications, SendInfo, WalletBalance,
};

fn bolt11(number: u8, amount_msat: u64, expiry_secs: u64) -> String {
    let secret = SecretKey::from_slice(&[7; 32]).unwrap();
    InvoiceBuilder::new(Currency::Signet)
        .description("test".into())
        .payment_hash(PaymentHash([number; 32]))
        .payment_secret(PaymentSecret([42; 32]))
        .current_timestamp()
        .expiry_time(std::time::Duration::from_secs(expiry_secs))
        .min_final_cltv_expiry_delta(144)
        .amount_milli_satoshis(amount_msat)
        .build_signed(|hash| Secp256k1::new().sign_ecdsa_recoverable(hash, &secret))
        .unwrap()
        .to_string()
}

fn invoice(number: u8, amount_msat: u64) -> Invoice {
    Invoice::parse(&bolt11(number, amount_msat, 3600)).unwrap()
}

fn hash(number: u8) -> String {
    hex_of(&[number; 32])
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn movement(
    id: u64,
    name: &str,
    hash: &str,
    sat: i64,
    fee: u64,
    status: MovementStatus,
) -> Movement {
    Movement {
        id,
        status,
        subsystem: MovementSubsystem {
            name: name.into(),
            kind: "x".into(),
        },
        intended_balance_sat: sat,
        effective_balance_sat: sat - fee as i64,
        offchain_fee_sat: fee,
        time: MovementTime {
            created_at: format!("2026-11-26T13:00:{:02}.000000-05:00", id % 60),
            updated_at: "2026-11-26T13:01:00.000000-05:00".into(),
            completed_at: None,
        },
        metadata: Some(serde_json::json!({ "payment_hash": hash })),
    }
}

#[derive(Default)]
struct FakeBarkd {
    fee_sat: Mutex<u64>,
    invoices: Mutex<VecDeque<String>>,
    receives: Mutex<HashMap<String, ReceiveInfo>>,
    history: Mutex<Vec<Movement>>,
    sends: Mutex<HashMap<String, SendState>>,
    pay_results: Mutex<VecDeque<ApiResult<()>>>,
    /// Movement recorded when a payment is submitted.
    on_pay: Mutex<Option<Movement>>,
    /// History after the next long poll, to drive waits.
    after_wait: Mutex<Option<Vec<Movement>>>,
    /// Errors returned by the next `history` calls before answering.
    history_errors: Mutex<VecDeque<ApiError>>,
    fee_error: Mutex<Option<ApiError>>,
    calls: Mutex<Vec<String>>,
}

impl FakeBarkd {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn call(&self, name: &str) {
        self.calls.lock().unwrap().push(name.into());
    }
}

#[async_trait]
impl BarkdApi for FakeBarkd {
    async fn fingerprint(&self) -> ApiResult<Option<String>> {
        unimplemented!("not used by the provider")
    }
    async fn network(&self) -> ApiResult<String> {
        unimplemented!("not used by the provider")
    }
    async fn balance(&self) -> ApiResult<WalletBalance> {
        Ok(WalletBalance { spendable_sat: 42 })
    }
    async fn lightning_pay_fee_sat(&self, _: u64) -> ApiResult<u64> {
        self.call("fee");
        if let Some(error) = self.fee_error.lock().unwrap().take() {
            return Err(error);
        }
        Ok(*self.fee_sat.lock().unwrap())
    }
    async fn create_invoice(&self, amount_sat: u64, _: &str, _: u32) -> ApiResult<String> {
        self.call(&format!("create_invoice {amount_sat}"));
        Ok(self.invoices.lock().unwrap().pop_front().unwrap())
    }
    async fn pay(&self, _: &str, amount_sat: Option<u64>) -> ApiResult<()> {
        self.call(&format!("pay {amount_sat:?}"));
        if let Some(movement) = self.on_pay.lock().unwrap().take() {
            self.history.lock().unwrap().push(movement);
        }
        self.pay_results
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(()))
    }
    async fn send(&self, payment_hash: &str) -> ApiResult<SendInfo> {
        Ok(SendInfo {
            payment_hash: payment_hash.into(),
            state: *self
                .sends
                .lock()
                .unwrap()
                .get(payment_hash)
                .unwrap_or(&SendState::Unknown),
        })
    }
    async fn receive(&self, payment_hash: &str) -> ApiResult<Option<ReceiveInfo>> {
        Ok(self.receives.lock().unwrap().get(payment_hash).cloned())
    }
    async fn history(&self) -> ApiResult<Vec<Movement>> {
        if let Some(error) = self.history_errors.lock().unwrap().pop_front() {
            return Err(error);
        }
        Ok(self.history.lock().unwrap().clone())
    }
    async fn wait(&self, _: Option<&str>) -> ApiResult<Notifications> {
        self.call("wait");
        if let Some(history) = self.after_wait.lock().unwrap().take() {
            *self.history.lock().unwrap() = history;
        }
        Ok(Notifications {
            resync: true,
            ..Default::default()
        })
    }
}

fn provider(fake: Arc<FakeBarkd>) -> (BarkProvider, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let index = Arc::new(InvoiceIndex::open(dir.path()).unwrap());
    let timing = Timing {
        retry_delay: std::time::Duration::from_millis(1),
        ..Timing::default()
    };
    (BarkProvider::new(fake, index, timing), dir)
}

#[tokio::test]
async fn a_fee_above_the_authorized_total_is_refused_before_paying() {
    let fake = Arc::new(FakeBarkd::default());
    *fake.fee_sat.lock().unwrap() = 20;
    let (wallet, _dir) = provider(Arc::clone(&fake));
    // Mesh's allowance on a 102 sat bill is max(3 sat, 1%) = 3 sat.
    let error = wallet
        .pay(&invoice(1, 102_000), 102_000, 105_000)
        .await
        .unwrap_err();
    assert!(matches!(error, PayError::NotSubmitted(_)), "{error}");
    assert!(error.to_string().contains("20 sat"), "{error}");
    assert!(!fake.calls().iter().any(|call| call.starts_with("pay")));
}

#[tokio::test]
async fn a_payment_within_the_total_is_submitted_and_reported() {
    let fake = Arc::new(FakeBarkd::default());
    *fake.fee_sat.lock().unwrap() = 20;
    *fake.on_pay.lock().unwrap() = Some(movement(
        9,
        "bark.lightning_send",
        &hash(2),
        -2000,
        20,
        MovementStatus::Pending,
    ));
    let (wallet, _dir) = provider(Arc::clone(&fake));
    let paid = wallet
        .pay(&invoice(2, 2_000_000), 2_000_000, 2_020_000)
        .await
        .unwrap();
    assert!(!paid.inbound);
    assert_eq!(paid.status, PaymentStatus::Pending);
    assert_eq!(paid.amount_msat, 2_000_000);
    assert_eq!(paid.fee_msat, 20_000);
    // The invoice carries its amount, so none is passed.
    assert!(fake.calls().contains(&"pay None".to_string()));
}

#[tokio::test]
async fn sub_sat_amounts_and_own_invoices_are_never_paid() {
    let fake = Arc::new(FakeBarkd::default());
    let (wallet, _dir) = provider(Arc::clone(&fake));
    let error = wallet
        .pay(&invoice(3, 1_500), 1_500, 100_000)
        .await
        .unwrap_err();
    assert!(matches!(error, PayError::NotSubmitted(_)), "{error}");

    fake.invoices
        .lock()
        .unwrap()
        .push_back(bolt11(4, 5_000, 600));
    let own = wallet.create_invoice(Some(5_000), 600).await.unwrap();
    let error = wallet.pay(&own, 5_000, 100_000).await.unwrap_err();
    assert!(error.to_string().contains("own invoice"), "{error}");
    assert!(!fake.calls().iter().any(|call| call.starts_with("pay")));
}

#[tokio::test]
async fn paying_again_reports_the_existing_payment() {
    let fake = Arc::new(FakeBarkd::default());
    fake.history.lock().unwrap().push(movement(
        5,
        "bark.lightning_send",
        &hash(5),
        -104,
        20,
        MovementStatus::Successful,
    ));
    let (wallet, _dir) = provider(Arc::clone(&fake));
    let paid = wallet
        .pay(&invoice(5, 104_000), 104_000, 200_000)
        .await
        .unwrap();
    assert_eq!(paid.status, PaymentStatus::Succeeded);
    assert!(paid.settled_at_ms.is_some());
    assert!(
        !fake
            .calls()
            .iter()
            .any(|call| call.starts_with("pay") || call == "fee")
    );
}

#[tokio::test]
async fn barkd_errors_keep_the_money_moved_distinction() {
    let fake = Arc::new(FakeBarkd::default());
    fake.pay_results.lock().unwrap().extend([
        Err(ApiError {
            kind: ApiErrorKind::InvalidRequest,
            message: "insufficient funds".into(),
        }),
        Err(ApiError::uncertain("connection reset")),
    ]);
    let (wallet, _dir) = provider(Arc::clone(&fake));
    let refused = wallet
        .pay(&invoice(6, 10_000), 10_000, 100_000)
        .await
        .unwrap_err();
    assert!(matches!(refused, PayError::NotSubmitted(_)), "{refused}");
    let uncertain = wallet
        .pay(&invoice(7, 10_000), 10_000, 100_000)
        .await
        .unwrap_err();
    assert!(matches!(uncertain, PayError::Uncertain(_)), "{uncertain}");
}

#[tokio::test]
async fn invoices_are_whole_sats_with_an_amount_and_tracked_until_paid() {
    let fake = Arc::new(FakeBarkd::default());
    let (wallet, _dir) = provider(Arc::clone(&fake));
    assert!(wallet.create_invoice(None, 600).await.is_err());
    assert!(wallet.create_invoice(Some(1_500), 600).await.is_err());
    assert!(fake.calls().is_empty(), "refused before asking barkd");

    fake.invoices
        .lock()
        .unwrap()
        .push_back(bolt11(8, 3_000, 600));
    let issued = wallet.create_invoice(Some(3_000), 600).await.unwrap();
    assert!(fake.calls().contains(&"create_invoice 3".to_string()));

    let unpaid = wallet.lookup(&issued.payment_hash).await.unwrap().unwrap();
    assert!(unpaid.inbound);
    assert_eq!(unpaid.status, PaymentStatus::Pending);
    assert_eq!(unpaid.status_msg.as_deref(), Some("unpaid"));

    fake.receives.lock().unwrap().insert(
        issued.payment_hash.clone(),
        ReceiveInfo {
            payment_hash: issued.payment_hash.clone(),
            state: ReceiveState::HtlcsReady,
            amount_sat: 3,
            settled_at: None,
        },
    );
    let arriving = wallet.wait_for_arrival(&issued.payment_hash).await.unwrap();
    assert!(arriving.is_claiming());

    fake.receives
        .lock()
        .unwrap()
        .get_mut(&issued.payment_hash)
        .unwrap()
        .state = ReceiveState::Settled;
    let settled = wallet.wait_for_payment(&issued.payment_hash).await.unwrap();
    assert_eq!(settled.status, PaymentStatus::Succeeded);
    assert_eq!(settled.amount_msat, 3_000);
}

#[tokio::test]
async fn an_invoice_that_ignores_the_requested_expiry_is_refused() {
    let fake = Arc::new(FakeBarkd::default());
    fake.invoices
        .lock()
        .unwrap()
        .push_back(bolt11(9, 3_000, 3600));
    let (wallet, _dir) = provider(fake);
    let error = wallet.create_invoice(Some(3_000), 60).await.unwrap_err();
    assert!(error.to_string().contains("expiry"), "{error}");
}

#[tokio::test]
async fn waiting_for_a_send_follows_barkd_history() {
    let fake = Arc::new(FakeBarkd::default());
    let pending = movement(
        11,
        "bark.lightning_send",
        &hash(11),
        -50,
        20,
        MovementStatus::Pending,
    );
    fake.history.lock().unwrap().push(pending.clone());
    *fake.after_wait.lock().unwrap() = Some(vec![Movement {
        status: MovementStatus::Successful,
        ..pending
    }]);
    let (wallet, _dir) = provider(Arc::clone(&fake));
    let done = wallet.wait_for_payment(&hash(11)).await.unwrap();
    assert_eq!(done.status, PaymentStatus::Succeeded);
    assert!(fake.calls().contains(&"wait".to_string()));
}

#[tokio::test]
async fn unknown_hashes_are_unknown_and_history_lists_lightning_only() {
    let fake = Arc::new(FakeBarkd::default());
    fake.history.lock().unwrap().extend([
        movement(
            1,
            "bark.arkoor",
            &hash(1),
            100_000,
            0,
            MovementStatus::Successful,
        ),
        movement(
            2,
            "bark.lightning_send",
            &hash(2),
            -1,
            20,
            MovementStatus::Successful,
        ),
        movement(
            3,
            "bark.lightning_receive",
            &hash(3),
            95,
            0,
            MovementStatus::Successful,
        ),
    ]);
    let (wallet, _dir) = provider(Arc::clone(&fake));
    assert_eq!(wallet.lookup(&hash(99)).await.unwrap(), None);
    fake.sends
        .lock()
        .unwrap()
        .insert(hash(98), SendState::PaymentInitiated);
    let in_flight = wallet.lookup(&hash(98)).await.unwrap().unwrap();
    assert_eq!(in_flight.status, PaymentStatus::Pending);

    let listed = wallet.transactions(10).await.unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed[0].inbound, "newest first");
    assert_eq!(listed[1].fee_msat, 20_000);
    assert_eq!(wallet.balance().await.unwrap().spendable_msat, 42_000);
}

fn amountless_bolt11(number: u8) -> String {
    let secret = SecretKey::from_slice(&[7; 32]).unwrap();
    InvoiceBuilder::new(Currency::Signet)
        .description("test".into())
        .payment_hash(PaymentHash([number; 32]))
        .payment_secret(PaymentSecret([42; 32]))
        .current_timestamp()
        .expiry_time(std::time::Duration::from_secs(3600))
        .min_final_cltv_expiry_delta(144)
        .build_signed(|hash| Secp256k1::new().sign_ecdsa_recoverable(hash, &secret))
        .unwrap()
        .to_string()
}

fn wallet_error(message: &str) -> ApiError {
    ApiError {
        kind: ApiErrorKind::Auth,
        message: message.into(),
    }
}

#[tokio::test]
async fn amountless_invoice_is_paid_with_the_host_amount() {
    let fake = Arc::new(FakeBarkd::default());
    let (wallet, _dir) = provider(Arc::clone(&fake));
    let invoice = Invoice::parse(&amountless_bolt11(20)).unwrap();
    wallet.pay(&invoice, 7_000, 100_000).await.unwrap();
    assert!(fake.calls().contains(&"pay Some(7)".to_string()));
}

#[tokio::test]
async fn refusals_before_sending_are_not_submitted() {
    let fake = Arc::new(FakeBarkd::default());
    let (wallet, _dir) = provider(Arc::clone(&fake));

    // Amount differs from the invoice.
    let error = wallet
        .pay(&invoice(21, 10_000), 9_000, 100_000)
        .await
        .unwrap_err();
    assert!(matches!(error, PayError::NotSubmitted(_)), "{error}");

    // Tampered metadata.
    let mut tampered = invoice(22, 10_000);
    tampered.amount_msat = Some(1_000);
    let error = wallet.pay(&tampered, 1_000, 100_000).await.unwrap_err();
    assert!(matches!(error, PayError::NotSubmitted(_)), "{error}");

    // The fee quote fails.
    *fake.fee_error.lock().unwrap() = Some(ApiError::uncertain("down"));
    let error = wallet
        .pay(&invoice(23, 10_000), 10_000, 100_000)
        .await
        .unwrap_err();
    assert!(matches!(error, PayError::NotSubmitted(_)), "{error}");

    // The idempotency lookup fails.
    fake.history_errors
        .lock()
        .unwrap()
        .push_back(ApiError::uncertain("down"));
    let error = wallet
        .pay(&invoice(24, 10_000), 10_000, 100_000)
        .await
        .unwrap_err();
    assert!(matches!(error, PayError::NotSubmitted(_)), "{error}");

    assert!(!fake.calls().iter().any(|call| call.starts_with("pay")));
}

#[tokio::test]
async fn an_expired_invoice_is_never_paid() {
    let fake = Arc::new(FakeBarkd::default());
    let (wallet, _dir) = provider(Arc::clone(&fake));
    let mut expired = invoice(25, 10_000);
    expired.expires_at_ms = 1;
    assert!(matches!(
        wallet.pay(&expired, 10_000, 100_000).await,
        Err(PayError::NotSubmitted(_))
    ));
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn a_payment_is_recorded_durably_before_it_is_submitted() {
    let fake = Arc::new(FakeBarkd::default());
    fake.pay_results
        .lock()
        .unwrap()
        .push_back(Err(ApiError::uncertain("timed out")));
    let dir = tempfile::tempdir().unwrap();
    let index = Arc::new(InvoiceIndex::open(dir.path()).unwrap());
    let wallet = BarkProvider::new(
        Arc::clone(&fake) as Arc<dyn BarkdApi>,
        index,
        Timing::default(),
    );
    let paying = invoice(26, 10_000);
    assert!(matches!(
        wallet.pay(&paying, 10_000, 100_000).await,
        Err(PayError::Uncertain(_))
    ));
    let reopened = InvoiceIndex::open(dir.path()).unwrap();
    let entry = reopened.get(&paying.payment_hash).unwrap();
    assert!(!entry.inbound);
    assert_eq!(entry.amount_msat, Some(10_000));
}

#[tokio::test]
async fn an_accepted_payment_without_a_record_yet_is_in_flight() {
    let fake = Arc::new(FakeBarkd::default());
    let (wallet, _dir) = provider(Arc::clone(&fake));
    let paid = wallet
        .pay(&invoice(27, 10_000), 10_000, 100_000)
        .await
        .unwrap();
    assert_eq!(paid.status, PaymentStatus::Pending);
    assert_eq!(paid.amount_msat, 10_000);
    assert!(!paid.inbound);
}

#[tokio::test]
async fn created_invoice_must_honor_the_amount() {
    let fake = Arc::new(FakeBarkd::default());
    fake.invoices
        .lock()
        .unwrap()
        .push_back(bolt11(28, 4_000, 600));
    let (wallet, _dir) = provider(fake);
    let error = wallet.create_invoice(Some(3_000), 600).await.unwrap_err();
    assert!(error.to_string().contains("different amount"), "{error}");
}

#[tokio::test]
async fn expired_unpaid_invoices_end_as_failed() {
    let fake = Arc::new(FakeBarkd::default());
    let dir = tempfile::tempdir().unwrap();
    let index = Arc::new(InvoiceIndex::open(dir.path()).unwrap());
    let now = mesh_llm_wallet::now_ms();
    index
        .insert(
            &hash(29),
            IssuedInvoice {
                created_at_ms: now - 10 * EXPIRY_GRACE_MS,
                expires_at_ms: now - 5 * EXPIRY_GRACE_MS,
                amount_msat: Some(1_000),
                inbound: true,
            },
            now,
        )
        .unwrap();
    let wallet = BarkProvider::new(
        Arc::clone(&fake) as Arc<dyn BarkdApi>,
        index,
        Timing::default(),
    );
    let failed = wallet.wait_for_payment(&hash(29)).await.unwrap();
    assert_eq!(failed.status, PaymentStatus::Failed);
    assert_eq!(failed.status_msg.as_deref(), Some("expired"));

    // barkd still awaiting payment on an expired invoice: failed too.
    fake.receives.lock().unwrap().insert(
        hash(29),
        ReceiveInfo {
            payment_hash: hash(29),
            state: ReceiveState::AwaitingPayment,
            amount_sat: 1,
            settled_at: None,
        },
    );
    let failed = wallet.lookup(&hash(29)).await.unwrap().unwrap();
    assert_eq!(failed.status, PaymentStatus::Failed);
}

#[tokio::test]
async fn failed_and_canceled_sends_are_failed() {
    let fake = Arc::new(FakeBarkd::default());
    fake.history.lock().unwrap().extend([
        movement(
            30,
            "bark.lightning_send",
            &hash(30),
            -5,
            0,
            MovementStatus::Failed,
        ),
        movement(
            31,
            "bark.lightning_send",
            &hash(31),
            -5,
            0,
            MovementStatus::Canceled,
        ),
    ]);
    let (wallet, _dir) = provider(fake);
    for number in [30, 31] {
        let payment = wallet.lookup(&hash(number)).await.unwrap().unwrap();
        assert_eq!(payment.status, PaymentStatus::Failed);
        assert!(payment.settled_at_ms.is_some());
    }
}

#[tokio::test]
async fn settlement_wait_rides_out_transport_errors() {
    let fake = Arc::new(FakeBarkd::default());
    fake.history.lock().unwrap().push(movement(
        32,
        "bark.lightning_send",
        &hash(32),
        -5,
        0,
        MovementStatus::Successful,
    ));
    fake.history_errors.lock().unwrap().extend([
        ApiError::uncertain("connection refused"),
        ApiError::uncertain("connection refused"),
    ]);
    let (wallet, _dir) = provider(fake);
    let done = wallet.wait_for_payment(&hash(32)).await.unwrap();
    assert_eq!(done.status, PaymentStatus::Succeeded);
}

#[tokio::test]
async fn settlement_wait_stops_on_a_wallet_error() {
    let fake = Arc::new(FakeBarkd::default());
    fake.history_errors
        .lock()
        .unwrap()
        .push_back(wallet_error("token refused"));
    let (wallet, _dir) = provider(fake);
    let error = wallet.wait_for_payment(&hash(33)).await.unwrap_err();
    assert!(error.to_string().contains("token refused"), "{error}");
}

#[tokio::test]
async fn transactions_respect_the_limit() {
    let fake = Arc::new(FakeBarkd::default());
    fake.history.lock().unwrap().extend((1..=5).map(|id| {
        movement(
            id,
            "bark.lightning_send",
            &hash(id as u8),
            -1,
            0,
            MovementStatus::Successful,
        )
    }));
    let (wallet, _dir) = provider(fake);
    assert!(wallet.transactions(0).await.is_err());
    assert!(wallet.transactions(1001).await.is_err());
    let two = wallet.transactions(2).await.unwrap();
    assert_eq!(two.len(), 2);
    assert!(two[0].created_at_ms >= two[1].created_at_ms);
}
