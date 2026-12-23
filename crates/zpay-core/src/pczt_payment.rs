//! Sums what a PCZT pays to an x402 recipient.
//!
//! A payer controls every field of the PCZT it submits, and extraction checks
//! only the proofs and signatures. `user_address`, `recipient`, and the amount
//! are descriptions that the network never sees. The note commitment is what the
//! transaction pays, so an output counts only when its description reproduces
//! that commitment.

use pczt::roles::verifier::{OrchardError, SaplingError, Verifier};
use zcash_address::ZcashAddress;
use zcash_keys::address::{Address, Receiver};

use crate::settle::{PcztSettlementError, PcztSettlementRequest};

/// Returns the total amount that the labelled outputs of `pczt` pay to
/// `request.pay_to`.
///
/// Fails if any labelled output pays another address, or cannot be checked.
pub(crate) fn matched_pczt_amount_zat(
    pczt: pczt::Pczt,
    request: &PcztSettlementRequest,
) -> Result<u64, PcztSettlementError> {
    let params = request.network.to_zally().to_parameters();
    let pay_to = PayTo {
        label: &request.pay_to,
        address: Address::decode(&params, &request.pay_to)
            .ok_or(PcztSettlementError::PayToMalformed)?
            .to_zcash_address(&params),
    };
    refuse_transparent_labels(&pczt)?;

    let mut matched_amount_zat = 0_u64;
    Verifier::new(pczt)
        .map_err(|err| not_verifiable(format!("invalid PCZT structure: {err:?}")))?
        .with_sapling(|bundle| {
            matched_amount_zat = pay_to
                .add_sapling_outputs(bundle, matched_amount_zat)
                .map_err(SaplingError::Custom)?;
            Ok(())
        })
        .map_err(sapling_bundle_error)?
        .with_orchard(|bundle| {
            matched_amount_zat = pay_to
                .add_orchard_outputs(bundle, "orchard", matched_amount_zat)
                .map_err(OrchardError::Custom)?;
            Ok(())
        })
        .map_err(|err| orchard_bundle_error("orchard", err))?
        .with_ironwood(|bundle| {
            matched_amount_zat = pay_to
                .add_orchard_outputs(bundle, "ironwood", matched_amount_zat)
                .map_err(OrchardError::Custom)?;
            Ok(())
        })
        .map_err(|err| orchard_bundle_error("ironwood", err))?;
    Ok(matched_amount_zat)
}

fn refuse_transparent_labels(pczt: &pczt::Pczt) -> Result<(), PcztSettlementError> {
    let transparent = pczt.transparent();
    let has_transparent_label = transparent
        .outputs()
        .iter()
        .any(|output| output.user_address().is_some())
        || transparent
            .pq_outputs()
            .iter()
            .any(|output| output.user_address().is_some());
    if has_transparent_label {
        return Err(not_verifiable(
            "transparent labelled outputs are not accepted by zcash exact yet".to_owned(),
        ));
    }
    Ok(())
}

struct PayTo<'a> {
    label: &'a str,
    address: ZcashAddress,
}

/// The payer's description of one labelled output, and whether the output's note
/// commitment confirms it.
struct LabelledOutput<'a> {
    pool: &'static str,
    label: &'a str,
    receiver: Option<Receiver>,
    amount_zat: Option<u64>,
    commitment_check: Result<(), String>,
}

impl PayTo<'_> {
    fn add_sapling_outputs(
        &self,
        bundle: &sapling::pczt::Bundle,
        matched_amount_zat: u64,
    ) -> Result<u64, PcztSettlementError> {
        bundle
            .outputs()
            .iter()
            .filter_map(|output| {
                Some(LabelledOutput {
                    pool: "sapling",
                    label: output.user_address().as_deref()?,
                    receiver: output.recipient().map(Receiver::Sapling),
                    amount_zat: output.value().map(|amount| amount.inner()),
                    commitment_check: output
                        .verify_note_commitment()
                        .map_err(|err| err.to_string()),
                })
            })
            .try_fold(matched_amount_zat, |sum, output| self.add(sum, output))
    }

    fn add_orchard_outputs(
        &self,
        bundle: &orchard::pczt::Bundle,
        pool: &'static str,
        matched_amount_zat: u64,
    ) -> Result<u64, PcztSettlementError> {
        bundle
            .actions()
            .iter()
            .filter_map(|action| {
                let output = action.output();
                Some(LabelledOutput {
                    pool,
                    label: output.user_address().as_deref()?,
                    receiver: output.recipient().map(Receiver::Orchard),
                    amount_zat: output.value().map(|amount| amount.inner()),
                    commitment_check: output
                        .verify_note_commitment(action.spend())
                        .map_err(|err| err.to_string()),
                })
            })
            .try_fold(matched_amount_zat, |sum, output| self.add(sum, output))
    }

    fn add(
        &self,
        matched_amount_zat: u64,
        output: LabelledOutput<'_>,
    ) -> Result<u64, PcztSettlementError> {
        let pool = output.pool;
        if output.label != self.label {
            return Err(PcztSettlementError::PaymentAddressMismatch);
        }
        let receiver = output
            .receiver
            .ok_or_else(|| not_verifiable(format!("{pool} output omitted recipient bytes")))?;
        let amount_zat = output
            .amount_zat
            .ok_or(PcztSettlementError::PaymentAmountMissing { pool })?;
        if !receiver.corresponds(&self.address) {
            return Err(PcztSettlementError::PaymentAddressMismatch);
        }
        output.commitment_check.map_err(|reason| {
            not_verifiable(format!(
                "{pool} output does not prove its recipient and amount: {reason}"
            ))
        })?;
        matched_amount_zat
            .checked_add(amount_zat)
            .ok_or(PcztSettlementError::PaymentAmountOverflow)
    }
}

const fn not_verifiable(reason: String) -> PcztSettlementError {
    PcztSettlementError::PaymentNotVerifiable { reason }
}

fn sapling_bundle_error(err: SaplingError<PcztSettlementError>) -> PcztSettlementError {
    match err {
        SaplingError::Custom(settlement_error) => settlement_error,
        SaplingError::Parser(parse_error) => {
            not_verifiable(format!("sapling bundle is invalid: {parse_error}"))
        }
        SaplingError::Verifier(verify_error) => {
            not_verifiable(format!("sapling bundle is invalid: {verify_error}"))
        }
    }
}

fn orchard_bundle_error(
    pool: &'static str,
    err: OrchardError<PcztSettlementError>,
) -> PcztSettlementError {
    match err {
        OrchardError::Custom(settlement_error) => settlement_error,
        OrchardError::Parse(parse_error) => {
            not_verifiable(format!("{pool} bundle is invalid: {parse_error}"))
        }
        OrchardError::Verify(verify_error) => {
            not_verifiable(format!("{pool} bundle is invalid: {verify_error}"))
        }
        OrchardError::UnsupportedConsensusBranchId => not_verifiable(format!(
            "{pool} is not supported by the PCZT's network upgrade"
        )),
    }
}

#[cfg(test)]
mod tests;
