-- zpay schema migration 0005: one transaction pays for at most one payment.
--
-- A settle attempt claims its transaction ID here before it broadcasts. The
-- primary key makes the first claimant the only one, across concurrent
-- requests and processes. Rows are never deleted: a released ID could pay for
-- a second payment. See ADR-0011.
--
-- `payment_id` is NULL for an x402 request without `zpayPaymentId`. Two such
-- requests cannot be told apart, so `is_credited` records that one of them
-- already succeeded.
--
-- `network` and `pay_to` are NULL only for rows this migration creates, because
-- `settlement_ledger` recorded neither.

CREATE TABLE transaction_claim (
    transaction_id          TEXT    PRIMARY KEY,
    network                 TEXT    CHECK (network IN ('mainnet', 'testnet', 'regtest')),
    payment_id              TEXT,
    pay_to                  TEXT,
    claimed_at_unix_seconds INTEGER NOT NULL,
    is_credited             INTEGER NOT NULL DEFAULT 0 CHECK (is_credited IN (0, 1)),
    CHECK (payment_id IS NULL OR is_credited = 0),
    CHECK ((network IS NULL) = (pay_to IS NULL))
);

-- Transactions settled before this migration belong to the payment that
-- settled first.
INSERT INTO transaction_claim (transaction_id, payment_id, claimed_at_unix_seconds)
SELECT transaction_id, payment_id, settled_at_unix_seconds
FROM (
    SELECT
        transaction_id,
        payment_id,
        settled_at_unix_seconds,
        ROW_NUMBER() OVER (
            PARTITION BY transaction_id
            ORDER BY settled_at_unix_seconds, payment_id
        ) AS settlement_order
    FROM settlement_ledger
    WHERE transaction_id IS NOT NULL
)
WHERE settlement_order = 1;

INSERT INTO zpay_schema_migrations (version, applied_at_ms, description)
VALUES (5, (unixepoch() * 1000), 'transaction_claim: one transaction pays for at most one payment (ADR-0011)');
