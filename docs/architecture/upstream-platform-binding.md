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
`10e1a27` (after release v0.3.0, on `zinder-client` 1.0).
This revision provides payment-disclosure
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
resolves, pinned exactly in the workspace `Cargo.toml`: `zcash_keys 0.17.0`,
`zcash_primitives 0.31.1`, `zcash_protocol 0.11.0`, `zcash_address 0.14.0`,
`zcash_proofs 0.31.0`, `pczt 0.10.0`, `orchard 0.16.0`, `sapling-crypto 0.9`,
and `zip32 0.3`. Advance the family together with zally so intra-workspace
types stay coherent. There is no `[patch.crates-io]` section.

### Network upgrade support

This cohort supports network upgrades through NU7. NU8 is active on Mainnet from
height 3,685,000 and on Testnet from height 4,726,000. From those heights:

- zspend and every other wallet built on the pinned zally sign for the NU7
  consensus branch, so the network rejects the transaction. zspend does not
  detect this, and the notes stay reserved until the transaction expires.
- `/settle` and the x402 routes cannot parse a transaction signed for NU8.
- `/zpay/v1/verify` cannot check a disclosure for a transaction mined under NU8.

Chain tip reads, wallet sync, and confirmation tracking by transaction ID still
work. Payments work on Regtest while NU8 is inactive. Payments on public
networks need a zally release on a cohort that supports NU8
(`zcash_protocol` 0.12 or later).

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
