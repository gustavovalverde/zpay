//! One transaction pays for at most one payment, in every supported store.
//!
//! The settle calls are zpay-core's own, over a stub chain that accepts every
//! transaction, so these tests cover the claim the way both routes take it.

use std::error::Error;
use std::sync::Arc;

use async_trait::async_trait;
use libsql::params;
use tempfile::TempDir;
use tokio::sync::Barrier;

use zally_chain::{SubmitOutcome, Submitter, SubmitterError};
use zally_core::{Network, TxId};
use zpay_core::settle::{
    PcztSettlementError, PcztSettlementRequest, VerifiedPcztSettlement,
    broadcast_verified_pczt_settlement,
};
use zpay_core::status::{SettlementLedger, SettlementLedgerStore, TransactionClaim};
use zpay_core::types::{PaymentId, PaymentNetwork, Zatoshis};
use zpay_store::{
    LibsqlSettlementLedgerStore, SCHEMA_VERSION, StoreConnection, open_and_migrate, run_migrations,
};

type TestOutcome = Result<(), Box<dyn Error>>;

const TRANSACTION_ID: &str = "abababababababababababababababababababababababababababababababab";
const CONCURRENT_REQUEST_COUNT: usize = 16;

/// Schema version 4, as the published migrations create it.
const V4_MIGRATIONS: [&str; 4] = [
    include_str!("../../migrations/0001_initial.sql"),
    include_str!("../../migrations/0002_reorg_aware_settlement.sql"),
    include_str!("../../migrations/0003_settlement_ledger_payee_and_amount.sql"),
    include_str!("../../migrations/0004_settlement_outcome_columns.sql"),
];

enum StubChain {
    Accepting,
    Rejecting,
    Unreachable,
}

#[async_trait]
impl Submitter for StubChain {
    fn network(&self) -> Network {
        Network::Testnet
    }

    async fn submit(&self, _raw_tx: &[u8]) -> Result<SubmitOutcome, SubmitterError> {
        // Let every concurrent request reach the chain before one records.
        tokio::task::yield_now().await;
        match self {
            Self::Accepting => Ok(SubmitOutcome::Accepted {
                tx_id: TxId::from_bytes([0xab; 32]),
            }),
            Self::Rejecting => Ok(SubmitOutcome::Rejected {
                reason: zally_chain::RejectionReason::Unknown,
                detail: "policy".to_owned(),
            }),
            Self::Unreachable => Err(SubmitterError::Unavailable {
                reason: "dial timeout".to_owned(),
            }),
        }
    }
}

fn payment(name: &str) -> PaymentId {
    PaymentId(name.to_owned())
}

/// Settles the fixture transaction and returns whether zpay reports success.
async fn settle<L: SettlementLedgerStore>(
    ledger: &L,
    payment_id: Option<&PaymentId>,
    chain: &StubChain,
) -> Result<bool, PcztSettlementError> {
    let request = PcztSettlementRequest {
        network: PaymentNetwork::Testnet,
        amount_zat: Zatoshis(50_000),
        pay_to: "utest1payee".to_owned(),
        pczt_bytes: Vec::new(),
    };
    let verified = VerifiedPcztSettlement {
        raw_tx_bytes: vec![0x05],
        transaction_id: TRANSACTION_ID.to_owned(),
        expiry_height: 100,
    };
    match broadcast_verified_pczt_settlement(&request, verified, payment_id, ledger, chain).await {
        Ok(outcome) => Ok(outcome.broadcast_outcome.is_success()),
        Err(PcztSettlementError::TransactionAlreadyUsed { transaction_id }) => {
            assert_eq!(transaction_id, TRANSACTION_ID);
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

fn store_url(temp: &TempDir) -> String {
    format!("file:{}", temp.path().join("zpay.libsql").display())
}

async fn libsql_ledger(temp: &TempDir) -> Result<LibsqlSettlementLedgerStore, Box<dyn Error>> {
    Ok(LibsqlSettlementLedgerStore::new(
        open_and_migrate(&store_url(temp), None).await?,
    ))
}

async fn assert_belongs_to_first_payment<L: SettlementLedgerStore>(ledger: &L) -> TestOutcome {
    let (paid, unpaid) = (payment("paid"), payment("unpaid"));
    assert!(settle(ledger, Some(&paid), &StubChain::Accepting).await?);
    assert!(settle(ledger, Some(&paid), &StubChain::Accepting).await?);
    assert!(!settle(ledger, Some(&unpaid), &StubChain::Accepting).await?);
    assert!(!settle(ledger, None, &StubChain::Accepting).await?);
    Ok(())
}

async fn assert_unidentified_request_succeeds_once<L: SettlementLedgerStore>(
    ledger: &L,
) -> TestOutcome {
    let unreachable = settle(ledger, None, &StubChain::Unreachable).await;
    assert!(matches!(
        unreachable,
        Err(PcztSettlementError::ChainUnavailable { .. })
    ));
    assert!(!settle(ledger, None, &StubChain::Rejecting).await?);
    assert!(settle(ledger, None, &StubChain::Accepting).await?);
    assert!(!settle(ledger, None, &StubChain::Accepting).await?);
    assert!(!settle(ledger, Some(&payment("later")), &StubChain::Accepting).await?);
    Ok(())
}

/// Claims for one payment on Testnet, then retries it on each network.
async fn assert_refuses_another_network<L: SettlementLedgerStore>(ledger: &L) -> TestOutcome {
    let claim_on = |network| TransactionClaim {
        transaction_id: TRANSACTION_ID.to_owned(),
        network: Some(network),
        payment_id: Some(payment("paid")),
        pay_to: Some("utest1payee".to_owned()),
        claimed_at_unix_seconds: 1_700_000_000,
        is_credited: false,
    };
    let first = claim_on(PaymentNetwork::Testnet);
    assert!(ledger.claim_transaction(first.clone()).await?);
    assert!(
        !ledger
            .claim_transaction(claim_on(PaymentNetwork::Mainnet))
            .await?
    );
    assert!(ledger.claim_transaction(first.clone()).await?);
    assert_eq!(
        ledger.find_transaction_claim(TRANSACTION_ID).await?,
        Some(first)
    );
    Ok(())
}

/// Runs one settle per entry of `requests` on its own task and ledger handle,
/// all released together, and returns how many succeeded.
async fn concurrent_success_count<L>(
    requests: Vec<(Arc<L>, Option<PaymentId>)>,
) -> Result<usize, Box<dyn Error>>
where
    L: SettlementLedgerStore + 'static,
{
    let barrier = Arc::new(Barrier::new(requests.len()));
    let tasks: Vec<_> = requests
        .into_iter()
        .map(|(ledger, payment_id)| {
            let barrier = Arc::clone(&barrier);
            tokio::spawn(async move {
                barrier.wait().await;
                loop {
                    let answer =
                        settle(ledger.as_ref(), payment_id.as_ref(), &StubChain::Accepting).await;
                    // A second connection to the file can find it locked. That
                    // is a retryable refusal, so retry as a client would.
                    if let Err(error @ PcztSettlementError::Storage(_)) = &answer {
                        assert!(error.is_retryable(), "{error}");
                        tokio::task::yield_now().await;
                        continue;
                    }
                    return answer;
                }
            })
        })
        .collect();
    let mut success_count = 0;
    for task in tasks {
        success_count += usize::from(task.await??);
    }
    Ok(success_count)
}

#[tokio::test]
async fn memory_transaction_belongs_to_the_first_payment() -> TestOutcome {
    assert_belongs_to_first_payment(&SettlementLedger::new()).await
}

#[tokio::test]
async fn libsql_transaction_belongs_to_the_first_payment() -> TestOutcome {
    let temp = TempDir::new()?;
    assert_belongs_to_first_payment(&libsql_ledger(&temp).await?).await
}

#[tokio::test]
async fn memory_unidentified_request_succeeds_once() -> TestOutcome {
    assert_unidentified_request_succeeds_once(&SettlementLedger::new()).await
}

#[tokio::test]
async fn libsql_unidentified_request_succeeds_once() -> TestOutcome {
    let temp = TempDir::new()?;
    assert_unidentified_request_succeeds_once(&libsql_ledger(&temp).await?).await
}

#[tokio::test]
async fn memory_claim_refuses_another_network() -> TestOutcome {
    assert_refuses_another_network(&SettlementLedger::new()).await
}

#[tokio::test]
async fn libsql_claim_refuses_another_network() -> TestOutcome {
    let temp = TempDir::new()?;
    assert_refuses_another_network(&libsql_ledger(&temp).await?).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn memory_concurrent_requests_succeed_once() -> TestOutcome {
    for is_identified in [true, false] {
        let ledger = Arc::new(SettlementLedger::new());
        let requests = (0..CONCURRENT_REQUEST_COUNT)
            .map(|index| {
                let payment_id = is_identified.then(|| payment(&format!("payment-{index}")));
                (Arc::clone(&ledger), payment_id)
            })
            .collect();
        assert_eq!(concurrent_success_count(requests).await?, 1);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn libsql_concurrent_requests_succeed_once() -> TestOutcome {
    for is_identified in [true, false] {
        let temp = TempDir::new()?;
        // Two connections stand in for two zpay processes on one database.
        let ledgers = [
            Arc::new(libsql_ledger(&temp).await?),
            Arc::new(libsql_ledger(&temp).await?),
        ];
        let requests = (0..CONCURRENT_REQUEST_COUNT)
            .map(|index| {
                let payment_id = is_identified.then(|| payment(&format!("payment-{index}")));
                (Arc::clone(&ledgers[index % ledgers.len()]), payment_id)
            })
            .collect();
        assert_eq!(concurrent_success_count(requests).await?, 1);
    }
    Ok(())
}

#[tokio::test]
async fn failed_broadcast_keeps_the_transaction_for_the_same_payment() -> TestOutcome {
    let temp = TempDir::new()?;
    let ledger = libsql_ledger(&temp).await?;
    let (first, second) = (payment("first"), payment("second"));

    assert!(!settle(&ledger, Some(&first), &StubChain::Rejecting).await?);
    assert!(!settle(&ledger, Some(&second), &StubChain::Accepting).await?);
    assert!(settle(&ledger, Some(&first), &StubChain::Accepting).await?);
    Ok(())
}

#[tokio::test]
async fn claims_survive_a_restart() -> TestOutcome {
    for payment_id in [Some(payment("paid")), None] {
        let temp = TempDir::new()?;
        let ledger = libsql_ledger(&temp).await?;
        assert!(settle(&ledger, payment_id.as_ref(), &StubChain::Accepting).await?);
        drop(ledger);

        let ledger = libsql_ledger(&temp).await?;
        assert!(!settle(&ledger, Some(&payment("unpaid")), &StubChain::Accepting).await?);
        assert!(!settle(&ledger, None, &StubChain::Accepting).await?);
        assert_eq!(
            settle(&ledger, payment_id.as_ref(), &StubChain::Accepting).await?,
            payment_id.is_some(),
        );
    }
    Ok(())
}

#[tokio::test]
async fn upgrade_credits_each_settled_transaction_to_its_first_payment() -> TestOutcome {
    let temp = TempDir::new()?;
    let connection = StoreConnection::open(&store_url(&temp), None).await?;
    for migration in V4_MIGRATIONS {
        connection.execute_transactional_batch(migration).await?;
    }
    for (payment_id, kind, transaction_id, upstream_message, settled_at) in [
        (
            "a-replayed",
            "duplicate",
            Some(TRANSACTION_ID),
            None,
            1_700_000_060,
        ),
        (
            "b-paid",
            "accepted",
            Some(TRANSACTION_ID),
            None,
            1_700_000_000,
        ),
        ("c-other", "accepted", Some("cdcd"), None, 1_700_000_100),
        (
            "d-rejected",
            "rejected",
            None,
            Some("policy"),
            1_700_000_200,
        ),
    ] {
        connection
            .execute(
                "INSERT INTO settlement_ledger (payment_id, broadcast_outcome_kind, \
                    transaction_id, upstream_message, settled_at_unix_seconds) \
                 VALUES (?, ?, ?, ?, ?)",
                params![
                    payment_id,
                    kind,
                    transaction_id,
                    upstream_message,
                    settled_at
                ],
            )
            .await?;
    }

    run_migrations(&connection).await?;
    run_migrations(&connection).await?;

    let mut rows = connection
        .query("SELECT MAX(version) FROM zpay_schema_migrations", params![])
        .await?;
    let version: i64 = rows.next().await?.ok_or("version row missing")?.get(0)?;
    assert_eq!(u32::try_from(version)?, SCHEMA_VERSION);
    let ledger = LibsqlSettlementLedgerStore::new(connection);
    assert_eq!(ledger.entry_count().await?, 4);
    let claim = ledger
        .find_transaction_claim(TRANSACTION_ID)
        .await?
        .ok_or("the settled transaction has no claim")?;
    assert_eq!(claim.payment_id, Some(payment("b-paid")));
    assert_eq!((claim.network, claim.pay_to), (None, None));
    assert_eq!(claim.claimed_at_unix_seconds, 1_700_000_000);
    assert_eq!(
        ledger
            .find_transaction_claim("cdcd")
            .await?
            .and_then(|claim| claim.payment_id),
        Some(payment("c-other"))
    );
    assert!(settle(&ledger, Some(&payment("b-paid")), &StubChain::Accepting).await?);
    assert!(!settle(&ledger, Some(&payment("new")), &StubChain::Accepting).await?);
    assert!(!settle(&ledger, None, &StubChain::Accepting).await?);
    Ok(())
}
