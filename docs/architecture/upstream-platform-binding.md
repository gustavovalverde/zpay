# Upstream Platform Binding

zpay depends on sibling Zcash-stack repositories and on unreleased Zcash
workspace commits. This document specifies what zpay pins, why, and what each
upstream is expected to provide.

## zally

[github.com/gustavovalverde/zally](https://github.com/gustavovalverde/zally)

Role: Rust wallet library. zpay's only library-shaped wallet dependency.

zpay depends on:

| Crate | Used by | For |
|-------|---------|-----|
| `zally-core` | `zpay-core`, `zspend-*` | `Zatoshis`, `TxId`, `Memo`, `Network`, `SignedPayload` newtypes. |
| `zally-chain` | `zpay-core`, `zpay-runtime`, `zspend-runtime` | `Submitter`, `ChainSource`, `ZinderChainSource`, `parse_transaction_expiry_height`. |
| `zally-keys` | `zspend-runtime` | `SeedSealing` trait, `AgeFileSealing`, `SealingPosture`. |
| `zally-storage` | `zpay-demo`, `zpay-e2e`, `zspend-runtime` | `Sqlite` wallet database adapter. |
| `zally-wallet` | `zspend-runtime` | `Wallet`, `SyncDriver`, transaction proposal and signing. |
| `zally-testkit` | tests | fixtures and mock chain sources. |

Pin: workspace `Cargo.toml` pins one git rev for every zally crate, currently
`39a1bfe` (after release v0.3.0, on `zinder-client` 1.0 and the NU8 crates).
This revision provides NU8 signing, payment-disclosure
production and verification, epoch-pinned native chain reads, separate
visible and settled tip semantics, typed Zinder transaction submission, and a
single-writer lock on each wallet database file.

zally treats `SubmitOutcome::Queued` as undecided. Its wallet calls resubmit a
queued transaction and fail with `BroadcastUnconfirmed` unless the node accepts
it. A `Submitter` that hands the transaction off for good, such as zspend's
`CaptureSubmitter`, must answer `Accepted`. zpay's settle path calls the
`Submitter` directly and keeps watching a queued transaction (see
[Facilitator plane](facilitator-plane.md)).

## zinder

[github.com/ZcashFoundation/zinder](https://github.com/ZcashFoundation/zinder)

Role: Zcash indexer. zpay's chain plane.

zpay depends on:

| Crate | Used by | For |
|-------|---------|-----|
| `zinder-client` | `zpay-runtime` | Native `ChainIndex` broadcast, chain epochs and events, transaction status, and disclosure fetches. |

Pin: `zinder-client` `=1.0.0-beta.1` from crates.io, the same version the
pinned zally revision resolves, so the `RemoteChainIndex` zpay hands to zally's
`ZinderSubmitter` is one type. Bump zally first, then zpay, whenever this
version changes.

The native contract restarted at revision 1 in zinder 1.0 under new service
names. A zpay build on zinder-client 0.10 reports a 1.0 server as unavailable,
so cut zpay and zinder over together. All 0.x zinder crates are yanked. zinder serves the
`ChainIndex` contract; the confirmation oracle needs
`chain.read.transaction_status_v1`, disclosure fetches need
`chain.read.transaction_bytes_v1`, settlement needs
`chain.broadcast.transaction_v1`, and the reorg subscription needs
`chain.events.chain_v1`.

Wallet deployments that claim Ironwood subtree-root coverage must observe the
`chain.read.subtree_roots_ironwood_v1` capability from zinder `ServerInfo`.

`ZPAY_CHAIN_SOURCE_URL` is the single zinder endpoint for broadcast, chain
observation, tip reads, and disclosure transaction fetch. There is no separate
fallback oracle. zpay reaches zinder directly in every supported deployment
(see [ADR-0003](../adrs/0003-zinder-as-chain-plane.md)).

The endpoint must be served by Zinder's native query process backed by a live
projector and canonical ingest process. Zinder's current Railway target is
ingest-only and is not a valid zpay chain source; no port substitution can make
that topology wallet-serving.

**Store schema.** A store written by zinder 0.x must be rebuilt for 1.0; follow
zinder's own upgrade runbook. zinder refuses chain-event cursors issued by the
previous store. zpay-runtime keeps its cursor only in memory and recovers with
a reconciliation sweep. zally persists its cursor in the zspend wallet database
and replaces a refused one on its own.

## librustzcash family

zpay uses the released librustzcash cohort that the pinned zally revision
resolves, pinned exactly in the workspace `Cargo.toml`: `zcash_keys 0.18.1`,
`zcash_primitives 0.32.1`, `zcash_protocol 0.12.1`, `zcash_address 0.15.1`,
`zcash_proofs 0.32.0`, `pczt 0.11.0`, `orchard 0.17.0`, `sapling-crypto 0.10`,
and `zip32 0.3`. Advance the family together with zally so intra-workspace
types stay coherent. There is no `[patch.crates-io]` section.

### Network upgrade support

zpay and zspend support network upgrades through NU8. NU8 is active on Mainnet
from height 3,685,000 and on Testnet from height 4,726,000. These limits apply
from those heights:

- **Sapling payees.** The network does not allow new value into the Sapling
  pool (ZIP 219). zspend can pay a Sapling address only from Sapling notes.
  Give each payee a unified address with an Orchard receiver as its `pay_to`.
- **Post-quantum payees.** zspend cannot pay a unified address whose only
  receiver is post-quantum. An address that also has an Orchard receiver works.
- **Post-quantum outputs in x402.** The x402 routes refuse a PCZT that labels a
  transparent or post-quantum output with a payment address.
- **Payments signed before NU8.** The network cannot mine a transaction signed
  for an earlier upgrade. zspend frees the notes when the transaction expires.
  Prepare and sign the payment again.

zspend answers `payment_request_invalid` for a payee it cannot pay. It checks
this before it signs, and the access token stays usable.

Automated tests sign with a funded in-process wallet at an NU8 height and settle
the transaction through zpay's routes with a test submitter. No payment on a
public network has been tested with this version.

## Version-pinning policy

- zally pins by git rev in `Cargo.toml`; `deny.toml` allows only that source.
  zinder-client and the librustzcash family pin by released crate version.
  Bumps land in their own PR citing the upstream change and the reason.
- HTTP-only relationships (fauzec, zentity) carry no crate pin; they are
  configured by env var and asserted by integration tests.

## Breaking-change protocol

When a sibling upstream ships a breaking change to a surface zpay depends on,
the rev bump lands in its own PR naming the upstream change. In the other
direction, a breaking change to zpay's own HTTP API ships as a new version
suffix in the wire path (`x402.v3.*`), with the prior version retired on a
sunset schedule.
