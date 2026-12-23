# 0011: Zcash x402 exact binding

## Status

Accepted.

## Context

x402 v2 defines a transport-neutral envelope and an HTTP facilitator API. The
`exact` scheme is implemented per network: each network binding must define the
network identifier, asset identifier, payment authorization material, verify
rules, and settlement rules.

The upstream x402 repository does not define a Zcash `exact` binding today.
zpay still needs a stable contract so resource-server authors, wallet authors,
and agents can implement against one vocabulary without copying the older zpay
lifecycle routes into the x402 namespace.

The Zcash pieces already exist in ZIPs:

- ZIP-321 defines payment request URIs, ZEC amount syntax, and memo transport.
- ZIP-316 defines Unified Addresses and network-specific address prefixes.
- ZIP-302 defines memo byte conventions.
- ZIP-311 defines payment disclosures for post-settlement receipt proof.
- ZIP-374 defines PCZT, the Partially Created Zcash Transaction format.

## Decision

zpay defines and implements a Zcash `exact` binding named
`x402-zcash-exact-v1`.

The x402 `PaymentRequirements` fields are:

| Field | Binding rule |
|-------|--------------|
| `scheme` | `exact` |
| `network` | `zcash:mainnet`, `zcash:testnet`, or `zcash:regtest` |
| `amount` | Integer zatoshis as a decimal string, greater than zero and no more than 21,000,000 ZEC |
| `asset` | `ZEC` |
| `payTo` | ZIP-316 Unified Address whose prefix matches `network` |
| `maxTimeoutSeconds` | Maximum wall-clock window accepted by the resource server |
| `extra.binding` | `x402-zcash-exact-v1` |
| `extra.amountUnit` | `zat` |
| `extra.zpayPaymentId` | Optional zpay-owned lifecycle id when the requirements came from `/zpay/v1/prepare` |

The x402 `PaymentPayload.payload` object for this binding is:

```json
{
  "format": "pczt-v2-extractable",
  "pczt": "<base64url ZIP-374 PCZT bytes>"
}
```

`pczt-v2-extractable` means a ZIP-374 PCZT that can be extracted into a
broadcastable Zcash transaction after zpay verifies the transaction effects.
The facilitator must reject authorization material that is not PCZT. Raw
transaction hex is not a valid Zcash x402 exact authorization because it does
not let the facilitator prove shielded recipient and amount semantics before
broadcast.

Verification for this binding proves all of these before returning
`isValid: true`:

- `x402Version` is 2 and the selected `accepted` requirements equal the
  supplied `paymentRequirements`.
- The PCZT is a ZIP-374 PCZT that parses and can be extracted.
- The payment amount equals `PaymentRequirements.amount` exactly.
- The recipient equals `PaymentRequirements.payTo`.
- The selected x402 network matches the configured chain plane used for
  settlement.
- When `extra.zpayPaymentId` is present, it names an existing prepared row
  whose network, recipient, amount, and expiry match the PCZT-backed
  requirements before zpay broadcasts.
- The transaction does not already pay for another payment. `/verify` reads this
  without reserving the transaction, so only `/settle` decides it.

Current verifier scope:

- The payer writes the PCZT's address label, recipient, and amount, and none of
  them reach the network. zpay counts a Sapling, Orchard, or Ironwood output only
  when its label equals `payTo`, its recipient is a receiver of `payTo`, and its
  recipient, amount, and note seed (`rseed`) reproduce the note commitment in the
  transaction. A mismatch is `zcash_exact_pczt_not_verifiable`.
- Every labelled output must therefore keep `recipient`, `value`, and `rseed`. A
  wallet that redacts one of them before it submits the PCZT is refused.
- zpay does not check that `payTo` can decrypt the note. A payer who corrupts the
  encrypted note still spends the funds, but the payee's wallet does not find
  them by scanning. A payee that must rule this out waits until its own wallet
  shows the payment.
- Transparent and post-quantum labelled outputs fail closed until zpay can verify
  the output script or commitment against `payTo`.
- PCZT `global.coin_type` is not exposed by the current upstream `pczt` API,
  so zpay enforces network through the x402 network id, address parser, and
  chain-plane network check. A future zally or librustzcash API should expose
  that field so zpay can add a pre-extraction coin-type check.
- `maxTimeoutSeconds` is carried and validated structurally. The current code
  does not yet map that wall-clock window to a chain-tip expiry window.
- The signed PCZT does not name the resource it pays for. zpay therefore limits
  each transaction to one payment, as described below. A future binding revision
  may add a resource hash inside PCZT proprietary fields.

Settlement must extract the PCZT, broadcast the transaction through the chain
plane, and return the txid in the official x402 `SettlementResponse`. When the
optional `extra.zpayPaymentId` extension is present, zpay also records the
settlement in the lifecycle ledger and removes the prepared row on a
success-kind broadcast outcome.

### One transaction pays for one payment

A payer can post the same signed PCZT many times, and the network answers a
repeat with "already known". Without a check, each repeat looks like a new
payment. zpay therefore keeps a claim for every transaction ID it settles, in the
`transaction_claim` table
([ADR-0004](0004-libsql-prepared-tx-cache.md)). `/x402/v2/settle` and
`/zpay/v1/settle` share it.

- zpay claims the transaction before it broadcasts. The primary key lets one
  claim win across concurrent requests, processes, and restarts. If the claim
  cannot be stored, zpay does not broadcast.
- A claim is never released, even when the broadcast fails. Any other payment
  needs its own transaction. The same payment can retry. With a `zpayPaymentId`
  whose outcome zpay has not recorded, it can retry only while the prepared
  payment is still valid. After that, zpay answers `zpay_payment_not_prepared`
  even if the transaction was broadcast, so check the transaction on chain before
  you ask the buyer to pay again.
- A claim records its network. zpay refuses the transaction for a payment on
  another network.
- zpay cannot tell who made a public transaction. If the transaction is broadcast
  before zpay receives it, another caller can claim it first, even with a copy
  that the network rejects. The buyer must then sign a new one. Send the
  transaction to zpay before anyone broadcasts it.
- **With `extra.zpayPaymentId`**, the transaction belongs to that payment. An
  exact retry succeeds again, also after settlement, unless the transaction
  expired unmined. Every other request with the transaction is refused.
  An x402 retry of a payment that settled before store schema version 5 is also
  refused, because zpay had not recorded its recipient. Check that transaction on
  chain.
- **Without `extra.zpayPaymentId`**, zpay cannot tell a retry from a second
  purchase of the same resource. The transaction succeeds once, and later
  requests are refused. A request that failed before success can be retried.

A refusal is `duplicate_settlement` on the x402 route and HTTP 409
`transaction_already_used` on `/zpay/v1/settle`. x402 defines
`duplicate_settlement` for the same replay in its Solana scheme. The x402
response names the transaction, so a merchant that lost the first response can
find the order it paid for.

zpay cannot check these, so the merchant must:

- Wait until the transaction is mined before it treats a success as payment.
  Success means that zpay sent the transaction to the network, not that it was
  mined.
- Request a new `zpayPaymentId` for each purchase, and release the goods once per
  ID. An exact retry returns success again.
- Without `zpayPaymentId`, treat `duplicate_settlement` as unpaid unless its own
  records tie the returned transaction to the same order.
- Accept each transaction ID once if it also settles through another facilitator,
  or another zpay deployment with its own store. A claim covers one store only.
- Do the same after losing or restoring the store, or with the `memory` backend,
  which forgets its claims on restart.

One transaction that pays two merchants still counts as one payment.

## Current implementation posture

The current code advertises the configured chain network from
`/x402/v2/supported`, verifies signed PCZT payment effects at
`/x402/v2/verify`, and extracts plus broadcasts the same PCZT at
`/x402/v2/settle`. Because extraction uses `zally-pczt::Extractor`, the
facilitator runtime must have Sapling verifying parameters available through
the platform default ZcashParams directory.

## Consequences

Agents get stable reason strings when they send an invalid Zcash exact request
to the facilitator:

- `zcash_exact_asset_unsupported`
- `zcash_exact_amount_invalid`
- `zcash_exact_pay_to_invalid`
- `zcash_exact_authorization_malformed`
- `zcash_exact_authorization_format_unsupported`
- `zcash_exact_pczt_malformed`
- `zcash_exact_network_mismatch`
- `zcash_exact_pay_to_mismatch`
- `zcash_exact_amount_mismatch`
- `zcash_exact_pczt_not_verifiable`
- `zcash_exact_pczt_not_extractable`
- `zpay_payment_id_invalid`
- `zpay_payment_not_prepared`
- `zpay_payment_requirements_mismatch`
- `zpay_payment_expiry_mismatch`
- `duplicate_settlement`
- `chain_unavailable`

The network identifiers are CAIP-2-style identifiers. If the upstream x402 or
CAIP ecosystem accepts different Zcash identifiers, this ADR must be
superseded before zpay changes discovery.

The `/zpay/v1/*` DPoP lifecycle remains a product API and does not become the
x402 binding.
