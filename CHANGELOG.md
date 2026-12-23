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

### Known limitations

- zpay and zspend cannot complete a payment on public Mainnet or Testnet. Both
  networks run NU8 (Mainnet from height 3,685,000, Testnet from 4,726,000), and
  the pinned zally and librustzcash releases support upgrades through NU7. Tip
  reads, wallet sync, and confirmation tracking still work. See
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

### Fixed

- The chain-event subscription recovers when zinder refuses its resume cursor
  because the cursor expired, does not decode, or came from a replaced store.
  Previously it kept retrying the refused cursor, and reorgs were caught only
  by the 60-second poll.

[Unreleased]: https://github.com/gustavovalverde/zpay/compare/main...HEAD
