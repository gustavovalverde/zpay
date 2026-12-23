# Facilitator Plane

The facilitator plane is zpay's Zcash payment lifecycle behind the
`/zpay/v1/*` product surface. It is distinct from the official x402 v2
facilitator surface, which is limited to `/supported`, `/verify`, and
`/settle`. The Zcash x402 `exact` binding is `x402-zcash-exact-v1`; the
official x402 surface advertises that binding and settles
`pczt-v2-extractable` authorizations. Each zpay lifecycle step has typed
inputs and typed outputs; no string-typed envelopes cross the plane.

## Lifecycle

```text
  +-----------+   +-----------+   +-----------+   +-----------+
  | advertise |-->|  prepare  |-->|  settle   |-->|  confirm  |
  +-----------+   +-----------+   +-----------+   +-----------+
        |               |              |                |
        v               v              v                v
  accepts[] from   payment_id +   broadcast        status snapshot
  the payee        ZIP-321 URI    outcome from      from the ledger +
  registry TOML    + protocol     zinder            chain view; reorg
                   memo                             downgrades apply
```

A payment holds no user spending key: the payer's wallet signs the
unbroadcast transaction and zpay broadcasts it. What the facilitator proves
at each step, and what it trusts, is fixed by
[ADR-0006](../adrs/0006-facilitator-trust-boundary.md).

## Advertise

The operator pre-registers each payee in the TOML file at
`ZPAY_PAYEES__CONFIG_PATH`:

```toml
[payees.aether-ai-shop]

[[payees.aether-ai-shop.accepts]]
scheme = "zcash"
network = "testnet"
pay_to = "utest1..."
amount_zat = 50000
max_validity_seconds = 120
```

`GET /zpay/v1/accepts?payee_id=aether-ai-shop` returns the payee's
`accepts[]` entries. Each `AcceptsEntry` carries `scheme`, `network`,
`pay_to`, `amount_zat`, `max_validity_seconds`, an optional
`expiry_delta_blocks`, and `merchant_requires_verify` (a UI-affordance flag,
default false). The registry is read once at startup; there is no hot-reload.

## Prepare

Input `PrepareRequest`: `{ payee_id, network, scheme, resource_uri, nonce,
evidence_pack_hash?, idempotency_key? }`. The agent's DPoP proof rides in the
`DPoP` request header, not the body.

Steps:

1. Resolve the payee's `accepts[]` entry for `(scheme, network)`.
2. Compose the protocol memo (`crate::binding::compose_binding_memo`):
   - byte 0: `PROTOCOL_MEMO_TAG` `0xFF` (ZIP-302 Arbitrary; see
     [ADR-0006](../adrs/0006-facilitator-trust-boundary.md))
   - byte 1: `PROTOCOL_MEMO_VERSION` `0x02`
   - bytes 2..34: `challenge_hash = SHA256("zpay/v1/challenge" || ...)`
   - bytes 34..66: `resource_hash = SHA256("zpay/v1/resource" || ...)`
   - bytes 66..98: the supplied `evidence_pack_hash`, present only when one
     is bound

   The prefix is 66 bytes without an evidence pack and 98 bytes with one; the
   wallet zero-pads it to a 512-byte ZIP-302 Arbitrary memo. Callers never
   pre-hash any input; the server derives the domain-separated hashes.
3. Derive `expiry_height` from the chain tip plus the delta. The default delta
   is 40 blocks before NU7 and 120 blocks from NU7, about 50 minutes either way.
   A payee can set its own `expiry_delta_blocks`. The network cannot mine the
   payment after `expiry_height`, so keep `max_validity_seconds` below the delta
   times the block spacing (25 seconds from NU7). The wallet must sign for this
   exact height: `/settle` refuses any other, including the wallet's own default.
4. Generate `payment_id` (ULID) and insert the prepared row with TTL.
5. Return `Preparation { payment_id, payment_uri, memo_bytes, expiry_height,
   amount_zat }`.

The product lifecycle agent hands `payment_uri` and `memo_bytes` to the payer's
wallet, which signs and returns `raw_tx_hex`. The official x402 path instead
uses `PaymentPayload.payload.format: "pczt-v2-extractable"`. zpay does not track
the outcome of a generic x402 request; it only records that the transaction is
used. A zpay-prepared x402 request may carry
`PaymentRequirements.extra.zpayPaymentId`; in that case `/x402/v2/settle`
records the broadcast outcome against the prepared row after proving the row
matches the x402 requirements.

## Settle

Input `SettleRequest`: `{ payment_id, raw_tx_hex }`. The DPoP proof is in the
request header.

Steps:

1. Look up the prepared row. If it is gone because this transaction already
   settled the payment, return the recorded outcome and stop. Otherwise 404.
2. Verify the DPoP `jkt` equals the `jkt` recorded at prepare; refuse a
   mismatch.
3. Parse `raw_tx_hex` through zally and verify the parsed `expiry_height`
   equals the prepared row's. The parse is transaction-version-agnostic
   across v5, v6, and v7. Recipient, amount, and memo content are not checked
   here; that is `/verify`'s job (ADR-0006).
4. Claim the transaction ID for this payment; 409 if it belongs to another one.
   zpay cannot tell who made a public transaction, so another caller can claim it
   first. Send it to zpay before anyone broadcasts it. See
   [ADR-0011](../adrs/0011-zcash-x402-exact-binding.md#one-transaction-pays-for-one-payment).
5. Broadcast through the `zally::Submitter` bound to zinder.
6. Record the typed outcome in `settlement_ledger`. The confirmation poll and the chain-event
   subscription pick the row up from here.
7. Return `SettlementOutcome { payment_id, broadcast_outcome, watch_id }`.
   `watch_id` is present only on success-kind outcomes.

`BroadcastOutcome` mirrors zinder's typed response: `accepted`, `duplicate`,
`invalid_encoding`, `rejected`, `unknown`.

`accepted` also covers a transaction the node has queued but not yet verified.
For a prepared payment, zpay keeps watching it because it can still be mined. If
the node drops it, the payment stays `broadcast` until its expiry height passes,
then reports `expired`, and the payer must prepare again. Treat only `mined` or
`final` as payment.

The x402 settle route also returns `success: true` for a queued transaction. zpay
does not track an x402 request without `zpayPaymentId`, so its payee must confirm
the returned transaction ID on chain.

There is no Proof-of-Human step at settle. Spend-policy authority for the
agent-signed path lives in the identity issuer (see
[ADR-0008](../adrs/0008-compliance-authority-placement.md)).

## Confirm

### Pull (`GET /zpay/v1/payments/{payment_id}`)

Projects the prepared row, the ledger row, and the shared chain view into a
`PaymentStatusSnapshot`: `{ payment_id, status, intent_posture,
broadcast_outcome, settled_at_unix_seconds, confirmation_count,
mined_block_height, reorg_count, settled }`.

`status` is one of:

- `awaiting`: prepared, not yet settled.
- `broadcast`: success-kind ledger row, not yet observed mined.
- `mined`: observed in a block, below the finality threshold.
- `final`: `confirmation_count >= ZPAY_FINALITY_DEPTH`. A UX milestone, not
  immutability; a reorg still returns it to `broadcast`.
- `failed`: failure-kind broadcast outcome.
- `never_issued`: no prepared and no ledger row.
- `expired`: prepared TTL passed without settling, or an unmined row whose
  `expiry_height` the visible tip has passed.

`settled` is true once the payment's `mined_block_height` is at or below the
chain's settled tip: the point past which no reorg can move it. When a reorg
drops a mined block, the ledger row downgrades (`mined_block_height` clears,
`confirmation_count` zeroes, `reorg_count` increments, `last_reorged_at`
stamps), and the status returns to `broadcast` or `expired`. See
[ADR-0009](../adrs/0009-settlement-lifecycle-and-finality.md).

### Stream (`GET /zpay/v1/payments/{payment_id}/events`)

Server-Sent Events. The stream emits a snapshot on connect and on every
change the background tasks publish (a confirmation, a reorg downgrade, an
expiry lapse). It closes after the first snapshot for which `settled` is true
or the status is terminal (`failed`, `never_issued`, `expired`); a `final`
snapshot that is not yet settled keeps the stream open.

## Verify

Input `VerifyRequest`:
`{ txid, expected_amount_zat, expected_pay_to, expected_disclosure_message_hex,
disclosure_payload_hex }`.

zpay runs the Zally-owned Draft1 and Zally Ironwood verifier in-process
(`zpay-core`; see [ADR-0015](../adrs/0015-zip311-draft1-verification.md)). A
`DisclosureFetcher` reads the exact mined transaction bytes and height from
zinder through `ZPAY_CHAIN_SOURCE_URL`.

Output `VerifyResponse` carries five independent axes:

- `cryptographic_verdict`: `valid`, `invalid_signature`, `malformed`, or
  `inconclusive`.
- `inconclusive_reason` (present only when inconclusive): `unsupported_pool`,
  `unknown_version`, `prevout_unresolved`, or `transaction_unavailable`.
- `chain_presence`: `mined`, `not_found`, or `oracle_unavailable`.
- `amount_reconciliation`: `match`, `mismatch`, or `not_checked`.
- `recipient_reconciliation`: `match`, `mismatch`, or `not_checked`.
- `message_reconciliation`: `match`, `mismatch`, or `not_checked`.
- `transaction_id`, `payment_id`, and `disclosed_value_zat`.

A caller reads success as `cryptographic_verdict == valid` and
`chain_presence == mined`, with all reconciliation axes equal to `match`.

## Typed errors

Each `zpay-core` module returns its own typed error enum.

`SettleError`:

| Variant | Retry |
|---------|-------|
| `PreparationNotFound { payment_id }` | not_retryable |
| `RawTxHexInvalid` | not_retryable |
| `TransactionMalformed { reason }` | not_retryable |
| `ExpiryHeightMismatch { prepared_expiry_height, signed_expiry_height }` | not_retryable |
| `ObsoleteMemoVersion { observed }` | not_retryable |
| `DpopMismatch` | not_retryable |
| `TransactionAlreadyUsed { transaction_id }` | not_retryable |
| `ChainUnavailable { reason }` | retryable |
| `Storage(StoreError)` | inherits |

`PrepareError`: `PayeeUnknown`, `SchemeNetworkUnsupported`,
`ExpiryHeightInvalid`, `TipOracle`, `Storage`. `VerifyError`: `PayloadInvalid`,
`ExpectedPayToInvalid`, `ExpectedDisclosureMessageInvalid` (the in-band
verdicts flow through `VerifyResponse`, not this enum).
`OracleError`: `Unavailable`, `ResponseMalformed`.

At the wire boundary each error renders as an `application/problem+json`
document with the fields `title`, `kind`, `detail`, and `retryable`. HTTP
status codes are in [error-vocabulary.md](../reference/error-vocabulary.md).

## Idempotency

`prepare` accepts an idempotency key. A second `prepare` from the same DPoP
`jkt` with the same `idempotency_key` returns the original preparation; the
store enforces uniqueness on the composite `(agent_dpop_jkt,
idempotency_key)`. A `duplicate` broadcast outcome at settle is the chain
plane's idempotent success on a re-broadcast of the same transaction. It counts
only for the payment that claimed the transaction.
