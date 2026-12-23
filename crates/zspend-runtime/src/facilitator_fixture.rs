//! An in-process zpay facilitator for tests that settle what zspend signs.
//!
//! It serves zpay's real routers over in-memory stores. Only the chain is a
//! fixture: a fixed tip and a submitter that accepts and records transactions, and
//! that lets concurrent requests overlap while they broadcast.

use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::json;
use tower::ServiceExt as _;
use zally_chain::{SubmitOutcome, Submitter, SubmitterError};
use zally_core::{Network, TxId};
use zally_testkit::{MockSubmitter, MockSubmitterHandle};
use zcash_payment_disclosure::PaymentDisclosure;
use zpay_core::accepts::{AcceptsEntry, PayeeRegistry};
use zpay_core::chain_status::ChainStatusCache;
use zpay_core::disclosure_fetcher::{DisclosedTransaction, DisclosureFetcher, FetchError};
use zpay_core::prepare::{Preparation, PreparedTxCache};
use zpay_core::status::{DEFAULT_FINALITY_DEPTH, SettlementLedger};
use zpay_core::tip::{ChainTipOracle, TipError};
use zpay_core::types::{PayeeId, PaymentNetwork, PaymentScheme, Zatoshis};
use zpay_core::verify::{
    DisclosureVerificationError, PaymentDisclosureVerifier, VerifiedPaymentDisclosure,
};
use zpay_testkit::{
    DpopKey, ResourceInfo, X402PcztPayment, X402SettleResponse, X402VerifyResponse,
    build_x402_pczt_facilitator_request,
};
use zpay_x402::{
    AppState, DpopExpectations, DpopInMemoryReplayStore, PaymentEventHub, RateLimiter,
};

type FixtureError = Box<dyn std::error::Error>;

const PAYEE_ID: &str = "aether-demo";
/// The Testnet receiver the checked-in demo payee registry uses.
pub(crate) const PAY_TO: &str = "utest10t56q4744d9ygg4l7uku7wzgp4kqhxpdajuf8vrgqn7pj6rpecpjfg3f56z95vkvc79tm3kqem0mx27dwp9arkkft56v9duyluqdw5az";
const HOST: &str = "zpay.test";
const RESOURCE_URL: &str = "https://example.test/resources/report";
const VALIDITY_SECONDS: u64 = 600;

struct FixedTip(u32);

impl ChainTipOracle for FixedTip {
    async fn current_tip(&self, _network: PaymentNetwork) -> Result<u32, TipError> {
        Ok(self.0)
    }
}

struct UnusedVerifier;

impl PaymentDisclosureVerifier for UnusedVerifier {
    fn verify_disclosure(
        &self,
        _disclosure: &PaymentDisclosure,
        _transaction: &DisclosedTransaction,
    ) -> Result<VerifiedPaymentDisclosure, DisclosureVerificationError> {
        Ok(VerifiedPaymentDisclosure::new(Vec::new()))
    }
}

struct UnusedFetcher;

impl DisclosureFetcher for UnusedFetcher {
    async fn fetch_transaction(&self, _txid: [u8; 32]) -> Result<DisclosedTransaction, FetchError> {
        Err(FetchError::Unavailable {
            reason: "test fixture: settlement does not fetch transactions".to_owned(),
        })
    }
}

/// Suspends each broadcast once, so requests joined on one task all reach the
/// chain before any of them records its outcome.
struct OverlappingSubmitter(MockSubmitter);

#[async_trait]
impl Submitter for OverlappingSubmitter {
    fn network(&self) -> Network {
        self.0.network()
    }

    async fn submit(&self, raw_tx: &[u8]) -> Result<SubmitOutcome, SubmitterError> {
        tokio::task::yield_now().await;
        self.0.submit(raw_tx).await
    }
}

/// zpay's lifecycle and x402 routes for one Testnet payee.
pub(crate) struct FacilitatorFixture {
    lifecycle: Router,
    x402: Router,
    submitter: MockSubmitterHandle,
    agent_key: DpopKey,
    amount_zat: u64,
}

impl FacilitatorFixture {
    pub(crate) fn new(tip_height: u32, amount_zat: u64) -> Result<Self, FixtureError> {
        let mut payees = PayeeRegistry::new();
        payees.register(
            PayeeId(PAYEE_ID.to_owned()),
            vec![AcceptsEntry {
                scheme: PaymentScheme::Zcash,
                network: PaymentNetwork::Testnet,
                pay_to: PAY_TO.to_owned(),
                amount_zat: Zatoshis(amount_zat),
                max_validity_seconds: VALIDITY_SECONDS,
                expiry_delta_blocks: None,
                merchant_requires_verify: false,
            }],
        );
        let submitter =
            MockSubmitter::accepting(Network::Testnet).with_tx_id_derivation(|raw_tx| {
                zally_chain::parse_transaction_id(raw_tx).unwrap_or(TxId::from_bytes([0; 32]))
            });
        let submitter_handle = submitter.handle();
        let state = AppState::new(
            Arc::new(PreparedTxCache::new()),
            Arc::new(SettlementLedger::new()),
            Arc::new(payees),
            Arc::new(OverlappingSubmitter(submitter)),
            Arc::new(UnusedVerifier),
            Arc::new(PaymentEventHub::default()),
            Arc::new(FixedTip(tip_height)),
            Arc::new(UnusedFetcher),
            Arc::new(DpopInMemoryReplayStore::new()),
            DpopExpectations::unbound("http"),
            DEFAULT_FINALITY_DEPTH,
            Arc::new(ChainStatusCache::new()),
            Arc::new(RateLimiter::new(0, 0)),
            false,
        );
        Ok(Self {
            lifecycle: zpay_x402::lifecycle_router(state.clone(), &[]),
            x402: zpay_x402::router(state, &[]),
            submitter: submitter_handle,
            agent_key: DpopKey::generate()?,
            amount_zat,
        })
    }

    /// Every transaction the facilitator has broadcast.
    pub(crate) fn submitted_bytes(&self) -> Vec<Vec<u8>> {
        self.submitter.submitted_bytes()
    }

    /// `POST /prepare` on the lifecycle router.
    pub(crate) async fn prepare(&self) -> Result<Preparation, FixtureError> {
        let body = json!({
            "payee_id": PAYEE_ID,
            "network": "testnet",
            "scheme": "zcash",
            "resource_uri": RESOURCE_URL,
            "nonce": "00000000-0000-0000-0000-0000000000aa",
        });
        let (status, prepared) = self.post_lifecycle("/prepare", &body).await?;
        if status != StatusCode::OK {
            return Err(format!("prepare answered {status}: {prepared}").into());
        }
        Ok(serde_json::from_value(prepared)?)
    }

    /// `POST /settle` on the lifecycle router.
    pub(crate) async fn settle(
        &self,
        payment_id: &str,
        raw_tx: &[u8],
    ) -> Result<(StatusCode, serde_json::Value), FixtureError> {
        let body = json!({ "payment_id": payment_id, "raw_tx_hex": hex::encode(raw_tx) });
        self.post_lifecycle("/settle", &body).await
    }

    /// `POST /settle` on the official x402 router. `None` omits `zpayPaymentId`,
    /// as a merchant that does not call `/prepare` does.
    pub(crate) async fn settle_x402(
        &self,
        payment_id: Option<&str>,
        pczt_base64: &str,
    ) -> Result<X402SettleResponse, FixtureError> {
        self.post_x402("/settle", payment_id, pczt_base64).await
    }

    /// `POST /verify` on the official x402 router.
    pub(crate) async fn verify_x402(
        &self,
        payment_id: Option<&str>,
        pczt_base64: &str,
    ) -> Result<X402VerifyResponse, FixtureError> {
        self.post_x402("/verify", payment_id, pczt_base64).await
    }

    async fn post_x402<R: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        payment_id: Option<&str>,
        pczt_base64: &str,
    ) -> Result<R, FixtureError> {
        let resource = ResourceInfo {
            url: RESOURCE_URL.to_owned(),
            description: None,
            mime_type: None,
            service_name: None,
            tags: Vec::new(),
            icon_url: None,
        };
        let mut request = build_x402_pczt_facilitator_request(X402PcztPayment {
            network: Network::Testnet,
            recipient: PAY_TO,
            amount_zat: self.amount_zat,
            payment_timeout_seconds: VALIDITY_SECONDS,
            payment_id: payment_id.unwrap_or_default(),
            resource: &resource,
            pczt_base64,
        });
        if payment_id.is_none() {
            for requirements in [
                &mut request.payment_requirements,
                &mut request.payment_payload.accepted,
            ] {
                requirements.extra.remove("zpayPaymentId");
            }
        }
        let request = Request::post(path)
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&request)?))?;
        let (_, answer) = send(&self.x402, request).await?;
        Ok(serde_json::from_value(answer)?)
    }

    async fn post_lifecycle(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<(StatusCode, serde_json::Value), FixtureError> {
        let proof = self.agent_key.mint_proof(
            "POST",
            &format!("http://{HOST}{path}"),
            "facilitator-test",
        )?;
        let request = Request::post(path)
            .header("content-type", "application/json")
            .header("host", HOST)
            .header("dpop", proof)
            .body(Body::from(body.to_string()))?;
        send(&self.lifecycle, request).await
    }
}

async fn send(
    router: &Router,
    request: Request<Body>,
) -> Result<(StatusCode, serde_json::Value), FixtureError> {
    let response = router.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = response.into_body().collect().await?.to_bytes();
    Ok((status, serde_json::from_slice(&bytes)?))
}
