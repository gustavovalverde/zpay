# Changelog

All notable changes to zpay are documented in this file.

This project follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
While in pre-1.0, every release is treated as potentially breaking; semantic
versioning resumes at 1.0.0.

## [Unreleased]

### Added

- Initial scaffold: workspace, lint baseline, ADRs 0001-0005, public-interfaces
  vocabulary spine, six crates (zpay-core, zpay-store, zpay-x402, zpay-mpp,
  zpay-runtime, zpay-testkit). x402 v2 routes return 501 pending Phase 4
  implementation; MPP routes are feature-gated off pending Phase 5.

- NU8 support. NU8 is active on Mainnet from height 3,685,000 and on Testnet from
  height 4,726,000. zspend signs transactions for NU8, and `/settle` and the x402
  routes accept them. No payment on a public network has been tested with this
  version.

### Known limitations

- From the NU8 heights, zspend can pay a Sapling address only from Sapling notes,
  and it cannot pay an address whose only receiver is post-quantum. Use a unified
  address with an Orchard receiver as `pay_to`. See
  [network upgrade support](docs/architecture/upstream-platform-binding.md#network-upgrade-support).

### Changed

- zpay, zspend, and the demo now require a zinder 1.0 server and use the
  published `zinder-client` 1.0.0-beta.1. zinder 0.x servers are not supported,
  and earlier zpay builds cannot connect to zinder 1.0. Upgrade both together.
- Building from source requires Rust 1.100.
- The Compose file reaches zinder as `http://zinder-testnet-index:9102`, the
  alias zinder 1.0's own Compose file registers. If your stack uses another
  name, set `ZPAY_CHAIN_SOURCE_URL` and `ZSPEND_CHAIN_SOURCE_URL`.
- Payment confirmation no longer needs zinder to store transaction bodies.
- zspend, the demo, and the e2e tool move from zally v0.2.0 to a revision after
  v0.3.0:
  - `fee` in the `/v1/payments/sign` response is the fee the transaction pays.
    It was always `0`.
  - A signed or abandoned payment keeps its notes reserved until the transaction
    expires, including after the wallet database is rebuilt.
  - The e2e tool's `shield` command resubmits a transaction the node has only
    queued, and fails with `BroadcastUnconfirmed` if the node does not accept it
    within 5 seconds. The transaction may still be mined.
  - Seeds are sealed with age 0.13. Seeds sealed by earlier builds still open.
  - The first start migrates the wallet database, and you cannot go back to an
    earlier build with it. This applies to zspend, `zpay-demo`, and the e2e tool,
    which each keep a wallet. Stop them and
    [back up every wallet volume or directory](docs/runbooks/zspend-seed.md#before-you-upgrade)
    first. The `zpay-demo` volume is the only copy of its seed.
  - Network fees are lower: 2,000 zatoshis instead of 10,000 for a typical
    shielded payment. Read the fee from the response instead of assuming it.
- `POST /v1/payments/sign` returns HTTP 400 with `payment_request_invalid` when
  zspend cannot pay the recipient address under the active network rules, or when
  the address expires before the payment does.
- `/zpay/v1/prepare` gives a payment 120 blocks to be mined from NU7, instead of
  40. This keeps the window at about 50 minutes with 25-second blocks. Set
  `expiry_delta_blocks` on a payee to choose another window.
- The x402 routes refuse a PCZT whose labelled outputs omit the recipient, value,
  or note seed (`rseed`), with `zcash_exact_pczt_not_verifiable` or
  `zcash_exact_amount_mismatch`. zspend and the demo keep these fields.
- One transaction settles one payment. A transaction that already pays for another
  payment is refused with `duplicate_settlement` on the x402 routes and HTTP 409
  `transaction_already_used` on `/zpay/v1/settle`. An x402 request without
  `zpayPaymentId` succeeds once per transaction, so send a new `zpayPaymentId` for
  each purchase if you need to retry after a lost response. Send the transaction
  to zpay before anyone broadcasts it, because another caller can claim a public
  transaction first. See
  [what the merchant must check](docs/adrs/0011-zcash-x402-exact-binding.md#one-transaction-pays-for-one-payment).
- An exact retry of a settled payment succeeds on both settle routes. It was
  refused as not prepared.
- The first start upgrades the zpay store to schema version 5. An earlier zpay
  cannot open it afterwards. Stop every zpay instance and
  [back up the store](docs/runbooks/railway-deploy.md#before-you-deploy-an-upgrade)
  first. An old zpay left running on the upgraded store settles payments without
  recording their transactions as used, so each can pay for a second purchase.

### Security

- `/x402/v2/verify` and `/x402/v2/settle` accepted a signed PCZT that described a
  payment to `payTo` while its transaction paid another address or another amount.
  A payer could get a success response without paying the merchant. zpay now checks
  each labelled output against the note commitment in the transaction. Earlier
  versions are affected on every network. If you relied on one, confirm on chain
  that the payments arrived.
- `/x402/v2/settle` and `/zpay/v1/settle` accepted the same transaction for more
  than one payment. A payer could pay once and get a success response for several
  purchases. zpay now ties each transaction to the first payment that submits it.
  Earlier versions are affected on every network. If you relied on one, also check
  that no transaction ID settled two orders, because each repeat arrived on chain
  only once:
  - For prepared payments, run this on the zpay store:
    `SELECT transaction_id, COUNT(*) FROM settlement_ledger WHERE transaction_id IS NOT NULL GROUP BY transaction_id HAVING COUNT(*) > 1`.
  - For x402 payments without `zpayPaymentId`, compare the transaction IDs in your
    own order records. zpay did not store them, so one of those transactions can
    still settle once more after the upgrade. Keep refusing the IDs you already
    accepted.

### Fixed

- The chain-event subscription recovers when zinder refuses its resume cursor
  because the cursor expired, does not decode, or came from a replaced store.
  Previously it kept retrying the refused cursor, and reorgs were caught only
  by the 60-second poll.

[Unreleased]: https://github.com/gustavovalverde/zpay/compare/main...HEAD
