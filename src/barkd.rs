//! The slice of barkd's REST API (`/api/v1`, barkd 0.9) this wallet uses,
//! behind a trait so the provider's money-moving rules can be tested without
//! a wallet. Shapes follow barkd's OpenAPI document (`docs/`).

use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// How a request failed, keeping what matters for "could money have moved".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiErrorKind {
    /// barkd rejected the request (HTTP 400). Nothing was attempted.
    InvalidRequest,
    /// The token was refused (HTTP 401/403). Nothing was attempted.
    Auth,
    /// barkd has no such resource (HTTP 404).
    NotFound,
    /// barkd failed after accepting the request, or the transport broke or
    /// timed out. The operation may have happened.
    Uncertain,
}

#[derive(Clone, Debug)]
pub struct ApiError {
    pub kind: ApiErrorKind,
    pub message: String,
}

impl ApiError {
    pub fn uncertain(message: impl Into<String>) -> Self {
        Self {
            kind: ApiErrorKind::Uncertain,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for ApiError {}

pub type ApiResult<T> = Result<T, ApiError>;

/// `GET /wallet/balance`, the fields this wallet reads.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct WalletBalance {
    pub spendable_sat: u64,
}

/// Lifecycle of an incoming Lightning payment (`LightningReceiveStateKind`).
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ReceiveState {
    AwaitingPayment,
    HtlcsReady,
    PreimageRevealed,
    Delivering,
    Settled,
    #[serde(other)]
    Other,
}

/// `GET /lightning/receives/{payment_hash}`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ReceiveInfo {
    pub payment_hash: String,
    pub state: ReceiveState,
    pub amount_sat: u64,
    #[serde(default)]
    pub settled_at: Option<String>,
}

/// Lifecycle of an outgoing Lightning payment (`LightningSendStateKind`).
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SendState {
    /// barkd has no record of this payment hash. It answers the same for a
    /// payment it never made and one that failed and was cleaned up, so this
    /// is never evidence of anything by itself.
    Unknown,
    Start,
    InputsLocked,
    HtlcReceived,
    PaymentInitiated,
    RevocableHtlcs,
    RevocationStuck,
    Paid,
    #[serde(other)]
    Other,
}

/// `GET /lightning/sends/{payment_hash}`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct SendInfo {
    pub payment_hash: String,
    pub state: SendState,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MovementStatus {
    Pending,
    Successful,
    Failed,
    Canceled,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct MovementSubsystem {
    pub name: String,
    pub kind: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct MovementTime {
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub completed_at: Option<String>,
}

/// One entry of barkd's wallet history (`Movement`), the fields this wallet
/// reads. Lightning movements carry the payment hash in `metadata`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Movement {
    pub id: u64,
    pub status: MovementStatus,
    pub subsystem: MovementSubsystem,
    pub intended_balance_sat: i64,
    pub effective_balance_sat: i64,
    pub offchain_fee_sat: u64,
    pub time: MovementTime,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
}

impl Movement {
    pub fn payment_hash(&self) -> Option<&str> {
        self.metadata.as_ref()?.get("payment_hash")?.as_str()
    }

    /// Lightning movements only: `Some(true)` for a receive, `Some(false)`
    /// for a send.
    pub fn lightning_direction(&self) -> Option<bool> {
        match self.subsystem.name.as_str() {
            "bark.lightning_receive" => Some(true),
            "bark.lightning_send" => Some(false),
            _ => None,
        }
    }
}

/// `GET /notifications/wait`: something changed in the wallet since `since`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Notifications {
    /// Payment hashes of Lightning movements that were created or updated.
    pub payment_hashes: Vec<String>,
    /// The stream lagged or a movement had no hash: re-check everything.
    pub resync: bool,
    /// Timestamp to pass as `since` next time.
    pub last_pushed_at: Option<String>,
}

#[async_trait]
pub trait BarkdApi: Send + Sync + 'static {
    /// The wallet's fingerprint, or `None` if barkd has no wallet.
    async fn fingerprint(&self) -> ApiResult<Option<String>>;
    /// The Ark server's network as barkd names it (`bitcoin`, `signet`, ...).
    async fn network(&self) -> ApiResult<String>;
    async fn balance(&self) -> ApiResult<WalletBalance>;
    /// The fee barkd would charge to pay `amount_sat` over Lightning.
    async fn lightning_pay_fee_sat(&self, amount_sat: u64) -> ApiResult<u64>;
    async fn create_invoice(
        &self,
        amount_sat: u64,
        description: &str,
        expiry_secs: u32,
    ) -> ApiResult<String>;
    /// Start paying `bolt11`. `amount_sat` only for an amountless invoice.
    async fn pay(&self, bolt11: &str, amount_sat: Option<u64>) -> ApiResult<()>;
    async fn send(&self, payment_hash: &str) -> ApiResult<SendInfo>;
    async fn receive(&self, payment_hash: &str) -> ApiResult<Option<ReceiveInfo>>;
    /// The wallet's history, as barkd returns it.
    async fn history(&self) -> ApiResult<Vec<Movement>>;
    /// Long-poll for wallet notifications newer than `since`.
    async fn wait(&self, since: Option<&str>) -> ApiResult<Notifications>;
}

/// [`BarkdApi`] over HTTP. Every call has a deadline; a timed-out call is
/// uncertain.
pub struct HttpBarkd {
    client: reqwest::Client,
    base: String,
    token: String,
    request_timeout: Duration,
    pay_timeout: Duration,
    long_poll: Duration,
}

impl HttpBarkd {
    pub fn new(
        barkd_url: &str,
        token: String,
        request_timeout: Duration,
        pay_timeout: Duration,
        long_poll: Duration,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            client: reqwest::Client::builder().build()?,
            base: format!("{}/api/v1", barkd_url.trim_end_matches('/')),
            token,
            request_timeout,
            pay_timeout,
            long_poll,
        })
    }

    async fn call<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
        timeout: Duration,
    ) -> ApiResult<T> {
        let response = request
            .bearer_auth(&self.token)
            .timeout(timeout)
            .send()
            .await
            .map_err(|error| ApiError::uncertain(format!("barkd request failed: {error}")))?;
        let status = response.status();
        let body = response
            .bytes()
            .await
            .map_err(|error| ApiError::uncertain(format!("barkd response unreadable: {error}")))?;
        if status.is_success() {
            return serde_json::from_slice(&body).map_err(|error| {
                ApiError::uncertain(format!("unexpected barkd response: {error}"))
            });
        }
        let message = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|value| value.get("message")?.as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("HTTP {status}"));
        let kind = match status.as_u16() {
            400 => ApiErrorKind::InvalidRequest,
            401 | 403 => ApiErrorKind::Auth,
            404 => ApiErrorKind::NotFound,
            _ => ApiErrorKind::Uncertain,
        };
        Err(ApiError { kind, message })
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.client.get(format!("{}{path}", self.base))
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client.post(format!("{}{path}", self.base))
    }
}

#[derive(Deserialize)]
struct FingerprintResponse {
    fingerprint: Option<String>,
}

#[derive(Deserialize)]
struct ArkInfo {
    network: String,
}

#[derive(Deserialize)]
struct FeeEstimate {
    fee_sat: u64,
}

#[derive(Deserialize)]
struct InvoiceResponse {
    invoice: String,
}

#[derive(Deserialize)]
struct WaitResponse {
    notifications: Vec<serde_json::Value>,
    last_pushed_at: Option<String>,
}

/// Read a long-poll answer: the payment hash of every Lightning movement it
/// mentions, or a resync when it lagged or mentions something unreadable.
fn notifications(response: WaitResponse) -> Notifications {
    let mut out = Notifications {
        last_pushed_at: response.last_pushed_at,
        ..Default::default()
    };
    for notification in response.notifications {
        let movement = notification
            .get("movement")
            .cloned()
            .and_then(|movement| serde_json::from_value::<Movement>(movement).ok());
        match movement {
            Some(movement) if movement.lightning_direction().is_none() => {}
            Some(movement) => match movement.payment_hash() {
                Some(hash) => out.payment_hashes.push(hash.to_owned()),
                None => out.resync = true,
            },
            None => out.resync = true,
        }
    }
    out
}

#[async_trait]
impl BarkdApi for HttpBarkd {
    async fn fingerprint(&self) -> ApiResult<Option<String>> {
        let response: FingerprintResponse =
            self.call(self.get("/wallet"), self.request_timeout).await?;
        Ok(response.fingerprint)
    }

    async fn network(&self) -> ApiResult<String> {
        let info: ArkInfo = self
            .call(self.get("/wallet/ark-info"), self.request_timeout)
            .await?;
        Ok(info.network)
    }

    async fn balance(&self) -> ApiResult<WalletBalance> {
        self.call(self.get("/wallet/balance"), self.request_timeout)
            .await
    }

    async fn lightning_pay_fee_sat(&self, amount_sat: u64) -> ApiResult<u64> {
        let estimate: FeeEstimate = self
            .call(
                self.get("/fees/lightning/pay")
                    .query(&[("amount_sat", amount_sat)]),
                self.request_timeout,
            )
            .await?;
        Ok(estimate.fee_sat)
    }

    async fn create_invoice(
        &self,
        amount_sat: u64,
        description: &str,
        expiry_secs: u32,
    ) -> ApiResult<String> {
        let response: InvoiceResponse = self
            .call(
                self.post("/lightning/receives/invoice")
                    .json(&serde_json::json!({
                        "amount_sat": amount_sat,
                        "description": description,
                        "expiry_secs": expiry_secs,
                    })),
                self.request_timeout,
            )
            .await?;
        Ok(response.invoice)
    }

    async fn pay(&self, bolt11: &str, amount_sat: Option<u64>) -> ApiResult<()> {
        let _: serde_json::Value = self
            .call(
                self.post("/lightning/pay").json(&serde_json::json!({
                    "destination": bolt11,
                    "amount_sat": amount_sat,
                })),
                self.pay_timeout,
            )
            .await?;
        Ok(())
    }

    async fn send(&self, payment_hash: &str) -> ApiResult<SendInfo> {
        self.call(
            self.get(&format!("/lightning/sends/{payment_hash}")),
            self.request_timeout,
        )
        .await
    }

    async fn receive(&self, payment_hash: &str) -> ApiResult<Option<ReceiveInfo>> {
        match self
            .call(
                self.get(&format!("/lightning/receives/{payment_hash}")),
                self.request_timeout,
            )
            .await
        {
            Ok(info) => Ok(Some(info)),
            Err(error) if error.kind == ApiErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn history(&self) -> ApiResult<Vec<Movement>> {
        self.call(self.get("/history"), self.request_timeout).await
    }

    async fn wait(&self, since: Option<&str>) -> ApiResult<Notifications> {
        let mut request = self.get("/notifications/wait");
        if let Some(since) = since {
            request = request.query(&[("since", since)]);
        }
        // barkd holds the request open until something happens; a quiet
        // wallet ends in a client timeout, which is not an error here.
        match self
            .call::<WaitResponse>(request, self.long_poll + self.request_timeout)
            .await
        {
            Ok(response) => Ok(notifications(response)),
            Err(error) if error.kind == ApiErrorKind::Uncertain => Ok(Notifications {
                resync: true,
                ..Default::default()
            }),
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movement(name: &str, hash: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "id": 6,
            "status": "pending",
            "subsystem": {"name": name, "kind": "send"},
            "intended_balance_sat": -1,
            "effective_balance_sat": -21,
            "offchain_fee_sat": 20,
            "sent_to": [], "received_on": [], "input_vtxos": [], "output_vtxos": [], "exited_vtxos": [],
            "time": {"created_at": "2026-11-26T13:35:56.812087-05:00", "updated_at": "2026-11-26T13:36:00.837948-05:00"},
            "metadata": hash.map(|hash| serde_json::json!({"payment_hash": hash})),
        })
    }

    #[test]
    fn movements_parse_as_barkd_sends_them() {
        let parsed: Movement =
            serde_json::from_value(movement("bark.lightning_send", Some("aa"))).unwrap();
        assert_eq!(parsed.payment_hash(), Some("aa"));
        assert_eq!(parsed.lightning_direction(), Some(false));
        assert_eq!(parsed.status, MovementStatus::Pending);
        assert_eq!(parsed.offchain_fee_sat, 20);
    }

    #[test]
    fn notifications_name_lightning_hashes_and_flag_the_rest() {
        let read = notifications(WaitResponse {
            notifications: vec![
                serde_json::json!({"type": "movement-created", "movement": movement("bark.lightning_send", Some("aa"))}),
                serde_json::json!({"type": "movement-updated", "movement": movement("bark.arkoor", None)}),
            ],
            last_pushed_at: Some("t".into()),
        });
        assert_eq!(read.payment_hashes, ["aa"]);
        assert!(!read.resync);
        assert_eq!(read.last_pushed_at.as_deref(), Some("t"));

        let lagged = notifications(WaitResponse {
            notifications: vec![serde_json::json!({"type": "channel-lagging"})],
            last_pushed_at: None,
        });
        assert!(lagged.resync);
    }

    #[test]
    fn states_parse_and_unknown_values_fall_back() {
        let send: SendInfo =
            serde_json::from_str(r#"{"payment_hash":"aa","state":"payment-initiated"}"#).unwrap();
        assert_eq!(send.state, SendState::PaymentInitiated);
        let future: SendInfo =
            serde_json::from_str(r#"{"payment_hash":"aa","state":"teleported"}"#).unwrap();
        assert_eq!(future.state, SendState::Other);
        let receive: ReceiveInfo = serde_json::from_str(
            r#"{"payment_hash":"aa","state":"htlcs-ready","amount_sat":5,"invoice":"x","htlc_vtxo_ids":[],"htlc_vtxos":[]}"#,
        )
        .unwrap();
        assert_eq!(receive.state, ReceiveState::HtlcsReady);
    }

    use crate::test_server::{Reply, serve};

    const TOKEN: &str = "s3cret-token";

    fn client(url: &str, timeout: Duration) -> HttpBarkd {
        HttpBarkd::new(
            url,
            TOKEN.into(),
            timeout,
            timeout,
            Duration::from_millis(50),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn requests_carry_the_token_and_the_shapes_barkd_expects() {
        let server = serve(vec![
            Reply::json(200, serde_json::json!({"spendable_sat": 7, "needs_refresh_sat": 0})),
            Reply::json(200, serde_json::json!({"gross_amount_sat": 122, "fee_sat": 20, "net_amount_sat": 102, "vtxos_spent": []})),
            Reply::json(200, serde_json::json!({"invoice": "lntbs1"})),
            Reply::json(200, serde_json::json!({"message": "ok", "payment_hash": "aa"})),
            Reply::json(200, serde_json::json!({"payment_hash": "aa", "state": "paid"})),
            Reply::json(200, serde_json::json!([])),
        ])
        .await;
        let api = client(&server.url, Duration::from_secs(5));
        assert_eq!(api.balance().await.unwrap().spendable_sat, 7);
        assert_eq!(api.lightning_pay_fee_sat(102).await.unwrap(), 20);
        assert_eq!(
            api.create_invoice(3, "mesh-llm", 600).await.unwrap(),
            "lntbs1"
        );
        api.pay("lntbs1", None).await.unwrap();
        assert_eq!(api.send("aa").await.unwrap().state, SendState::Paid);
        assert!(api.history().await.unwrap().is_empty());

        let requests = server.requests();
        let targets: Vec<_> = requests
            .iter()
            .map(|request| format!("{} {}", request.method, request.target))
            .collect();
        assert_eq!(
            targets,
            [
                "GET /api/v1/wallet/balance",
                "GET /api/v1/fees/lightning/pay?amount_sat=102",
                "POST /api/v1/lightning/receives/invoice",
                "POST /api/v1/lightning/pay",
                "GET /api/v1/lightning/sends/aa",
                "GET /api/v1/history",
            ]
        );
        for request in &requests {
            assert_eq!(
                request.authorization.as_deref(),
                Some("Bearer s3cret-token")
            );
        }
        let invoice: serde_json::Value = serde_json::from_str(&requests[2].body).unwrap();
        assert_eq!(invoice["amount_sat"], 3);
        assert_eq!(invoice["expiry_secs"], 600);
        assert_eq!(invoice["description"], "mesh-llm");
        let pay: serde_json::Value = serde_json::from_str(&requests[3].body).unwrap();
        assert_eq!(pay["destination"], "lntbs1");
        assert!(pay["amount_sat"].is_null());
    }

    #[tokio::test]
    async fn status_codes_keep_the_money_moved_distinction() {
        let server = serve(vec![
            Reply::json(400, serde_json::json!({"message": "insufficient funds"})),
            Reply::json(401, serde_json::json!({"message": "bad token"})),
            Reply::json(
                404,
                serde_json::json!({"message": "no such receive", "resources": []}),
            ),
            Reply::json(500, serde_json::json!({"message": "server failed"})),
            Reply::raw(200, "not json"),
        ])
        .await;
        let api = client(&server.url, Duration::from_secs(5));
        let refused = api.pay("lntbs1", None).await.unwrap_err();
        assert_eq!(refused.kind, ApiErrorKind::InvalidRequest);
        assert_eq!(refused.message, "insufficient funds");
        assert_eq!(api.balance().await.unwrap_err().kind, ApiErrorKind::Auth);
        assert_eq!(api.receive("aa").await.unwrap(), None);
        assert_eq!(
            api.pay("lntbs1", None).await.unwrap_err().kind,
            ApiErrorKind::Uncertain
        );
        assert_eq!(
            api.history().await.unwrap_err().kind,
            ApiErrorKind::Uncertain
        );
    }

    #[tokio::test]
    async fn a_slow_or_absent_barkd_is_uncertain_and_never_leaks_the_token() {
        let server = serve(vec![
            Reply::json(200, serde_json::json!({"message": "ok"})).slow(Duration::from_millis(500)),
        ])
        .await;
        let error = client(&server.url, Duration::from_millis(100))
            .pay("lntbs1", None)
            .await
            .unwrap_err();
        assert_eq!(error.kind, ApiErrorKind::Uncertain);
        assert!(!error.to_string().contains(TOKEN), "{error}");

        let unreachable = client("http://127.0.0.1:9", Duration::from_secs(2))
            .balance()
            .await
            .unwrap_err();
        assert_eq!(unreachable.kind, ApiErrorKind::Uncertain);
        assert!(!unreachable.to_string().contains(TOKEN), "{unreachable}");
    }

    #[tokio::test]
    async fn long_polls_pass_the_cursor_and_a_quiet_wallet_means_resync() {
        let server = serve(vec![
            Reply::json(200, serde_json::json!({
                "notifications": [{"type": "movement-created", "movement": movement("bark.lightning_receive", Some("bb"))}],
                "last_pushed_at": "2026-11-26T18:00:01Z",
            })),
            Reply::json(200, serde_json::json!({"notifications": [], "last_pushed_at": null}))
                .slow(Duration::from_secs(3)),
        ])
        .await;
        let api = client(&server.url, Duration::from_millis(200));
        let woke = api.wait(Some("2026-11-26T18:00:00+00:00")).await.unwrap();
        assert_eq!(woke.payment_hashes, ["bb"]);
        assert_eq!(woke.last_pushed_at.as_deref(), Some("2026-11-26T18:00:01Z"));
        let quiet = api.wait(None).await.unwrap();
        assert!(quiet.resync);

        let requests = server.requests();
        assert_eq!(
            requests[0].target,
            "/api/v1/notifications/wait?since=2026-11-26T18%3A00%3A00%2B00%3A00"
        );
        assert_eq!(requests[1].target, "/api/v1/notifications/wait");
    }
}
