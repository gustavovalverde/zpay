use std::convert::Infallible;

use ::transparent::address::TransparentAddress;
use ::transparent::bundle::{OutPoint, TxOut, pq};
use pczt::Pczt;
use pczt::roles::creator::Creator;
use pczt::roles::redactor::Redactor;
use pczt::roles::updater::Updater;
use zcash_keys::address::Receiver;
use zcash_primitives::transaction::TxVersion;
use zcash_primitives::transaction::builder::{BuildConfig, Builder, BundlePadding};
use zcash_primitives::transaction::fees::zip317::FeeRule;
use zcash_protocol::consensus::BlockHeight;
use zcash_protocol::memo::MemoBytes;
use zcash_protocol::value::Zatoshis as BuilderZatoshis;

use super::matched_pczt_amount_zat;
use crate::settle::{PcztSettlementError, PcztSettlementRequest};
use crate::types::{PaymentNetwork, Zatoshis};

type TestError = Box<dyn std::error::Error>;
type TestBuilder = Builder<zally_core::NetworkParameters, ()>;

const PAID_ZAT: u64 = 5_000_000;
/// Encodes to as many bytes as `PAID_ZAT`, so a forgery keeps the PCZT layout.
const CLAIMED_ZAT: u64 = 6_000_000;

const NU8_HEIGHT: u32 = 4_730_000;
const PAYEE_SEED: u8 = 7;
const ATTACKER_SEED: u8 = 8;

/// A shielded pool, tested at a Testnet height where it accepts new value.
#[derive(Clone, Copy, Debug)]
enum Pool {
    Sapling,
    Orchard,
    Ironwood,
}

const POOLS: [Pool; 3] = [Pool::Sapling, Pool::Orchard, Pool::Ironwood];

impl Pool {
    const fn height(self) -> u32 {
        match self {
            Self::Sapling => 4_500_000,
            Self::Orchard => 3_000_000,
            Self::Ironwood => NU8_HEIGHT,
        }
    }

    fn receiver(self, seed: u8) -> Result<Receiver, TestError> {
        Ok(match self {
            Self::Sapling => Receiver::Sapling(
                sapling::zip32::ExtendedSpendingKey::master(&[seed; 32])
                    .ok_or("seed is not a Sapling spending key")?
                    .default_address()
                    .1,
            ),
            Self::Orchard | Self::Ironwood => {
                let spending_key = orchard::keys::SpendingKey::from_bytes([seed; 32])
                    .into_option()
                    .ok_or("seed is not an Orchard spending key")?;
                Receiver::Orchard(
                    orchard::keys::FullViewingKey::from(&spending_key)
                        .address_at(0_u32, orchard::keys::Scope::External),
                )
            }
        })
    }
}

fn address_of(receiver: &Receiver) -> String {
    receiver
        .to_zcash_address(zcash_protocol::consensus::NetworkType::Test)
        .encode()
}

fn recipient_bytes(receiver: &Receiver) -> Result<[u8; 43], TestError> {
    match receiver {
        Receiver::Sapling(address) => Ok(address.to_bytes()),
        Receiver::Orchard(address) => Ok(address.to_raw_address_bytes()),
        Receiver::Transparent(_) | Receiver::PqP2sh(_) => Err("not a shielded receiver".into()),
    }
}

/// Builds a PCZT that spends one transparent coin on the outputs `add_outputs` adds.
fn build_pczt(
    height: u32,
    add_outputs: impl Fn(&mut TestBuilder) -> Result<(), TestError>,
) -> Result<Pczt, TestError> {
    let fee_rule = FeeRule::standard();
    let builder_for = |coin_zat: u64| -> Result<TestBuilder, TestError> {
        let mut builder = Builder::new(
            zally_core::Network::Testnet.to_parameters(),
            BlockHeight::from_u32(height),
            BuildConfig::Standard {
                sapling_anchor: Some(sapling::Anchor::empty_tree()),
                orchard_anchor: Some(orchard::Anchor::empty_tree()),
                ironwood_anchor: Some(orchard::Anchor::empty_tree()),
                orchard_padding: BundlePadding::DEFAULT,
                ironwood_padding: BundlePadding::DEFAULT,
            },
        );
        let coin_key = secp256k1::SecretKey::from_secret_bytes([1; 32])?.public_key();
        let coin_address = TransparentAddress::from_pubkey(&coin_key);
        builder.add_transparent_p2pkh_input(
            coin_key,
            OutPoint::new([1; 32], 0),
            TxOut::new(
                BuilderZatoshis::from_u64(coin_zat)?,
                coin_address.script().into(),
            ),
        )?;
        add_outputs(&mut builder)?;
        Ok(builder)
    };
    let fee = builder_for(PAID_ZAT)?
        .get_fee(&fee_rule)
        .map_err(|err| err.to_string())?;
    let fee_zat = u64::from(fee);
    let parts = builder_for(PAID_ZAT + fee_zat)?
        .build_for_pczt(rand::rng(), &fee_rule)?
        .pczt_parts;
    Creator::build_from_parts(parts).map_err(|err| format!("{err:?}").into())
}

/// Builds a PCZT that pays `PAID_ZAT` to `recipient` and labels the output with
/// `label`.
fn labelled_payment(pool: Pool, recipient: &Receiver, label: &str) -> Result<Pczt, TestError> {
    let paid = BuilderZatoshis::from_u64(PAID_ZAT)?;
    let pczt =
        build_pczt(pool.height(), |builder| {
            match (pool, recipient) {
                (Pool::Sapling, Receiver::Sapling(address)) => builder
                    .add_sapling_output::<Infallible>(None, *address, paid, MemoBytes::empty()),
                (Pool::Orchard, Receiver::Orchard(address)) => builder
                    .add_orchard_output::<Infallible>(None, *address, paid, MemoBytes::empty()),
                (Pool::Ironwood, Receiver::Orchard(address)) => builder
                    .add_ironwood_output::<Infallible>(None, *address, paid, MemoBytes::empty()),
                _ => return Err("the receiver does not match the pool".into()),
            }
            .map_err(Into::into)
        })?;
    let paid_recipient = Some(recipient_bytes(recipient)?);
    let index = match pool {
        Pool::Sapling => pczt
            .sapling()
            .outputs()
            .iter()
            .position(|output| *output.recipient() == paid_recipient),
        Pool::Orchard => action_paying(pczt.orchard(), paid_recipient),
        Pool::Ironwood => action_paying(pczt.ironwood(), paid_recipient),
    }
    .ok_or("the PCZT has no output for the recipient")?;
    let label = label.to_owned();
    let updater = Updater::new(pczt).map_err(|err| format!("{err:?}"))?;
    let updater = match pool {
        Pool::Sapling => updater
            .update_sapling_with(|mut bundle| {
                bundle.update_output_with(index, |mut output| {
                    output.set_user_address(label);
                    Ok(())
                })
            })
            .map_err(|err| format!("{err:?}"))?,
        Pool::Orchard => updater
            .update_orchard_with(|mut bundle| {
                bundle.update_action_with(index, |mut action| {
                    action.set_output_user_address(label);
                    Ok(())
                })
            })
            .map_err(|err| format!("{err:?}"))?,
        Pool::Ironwood => updater
            .update_ironwood_with(|mut bundle| {
                bundle.update_action_with(index, |mut action| {
                    action.set_output_user_address(label);
                    Ok(())
                })
            })
            .map_err(|err| format!("{err:?}"))?,
    };
    Ok(updater.finish())
}

fn action_paying(bundle: &pczt::orchard::Bundle, recipient: Option<[u8; 43]>) -> Option<usize> {
    bundle
        .actions()
        .iter()
        .position(|action| *action.output().recipient() == recipient)
}

/// Replaces the only occurrence of `original` in the serialized PCZT.
fn forge(pczt: Pczt, original: &[u8], forged: &[u8]) -> Result<Pczt, TestError> {
    let mut bytes = pczt.serialize().map_err(|err| format!("{err:?}"))?;
    let mut positions = bytes
        .windows(original.len())
        .enumerate()
        .filter_map(|(position, window)| (window == original).then_some(position));
    let start = positions.next().ok_or("the field is not in the PCZT")?;
    if positions.next().is_some() {
        return Err("the field is not unique in the PCZT".into());
    }
    drop(positions);
    bytes[start..start + original.len()].copy_from_slice(forged);
    Pczt::parse(&bytes).map_err(|err| format!("{err:?}").into())
}

/// The recipient and value fields as they sit next to each other in a PCZT.
fn recipient_and_value(recipient: [u8; 43], amount_zat: u64) -> Vec<u8> {
    let mut field = recipient.to_vec();
    field.push(1);
    let mut rest = amount_zat;
    while rest >= 0x80 {
        field.push(u8::try_from(rest & 0x7f).unwrap_or_default() | 0x80);
        rest >>= 7;
    }
    field.push(u8::try_from(rest).unwrap_or_default());
    field
}

fn matched_zat(pczt: Pczt, pay_to: &str, amount_zat: u64) -> Result<u64, PcztSettlementError> {
    matched_pczt_amount_zat(
        pczt,
        &PcztSettlementRequest {
            network: PaymentNetwork::Testnet,
            amount_zat: Zatoshis(amount_zat),
            pay_to: pay_to.to_owned(),
            pczt_bytes: Vec::new(),
        },
    )
}

#[test]
fn honest_labelled_payment_counts_in_every_shielded_pool() -> Result<(), TestError> {
    for pool in POOLS {
        let payee = pool.receiver(PAYEE_SEED)?;
        let pay_to = address_of(&payee);
        let pczt = labelled_payment(pool, &payee, &pay_to)?;
        assert_eq!(matched_zat(pczt, &pay_to, PAID_ZAT)?, PAID_ZAT, "{pool:?}");
    }
    Ok(())
}

#[test]
fn recipient_that_the_note_commitment_contradicts_is_refused() -> Result<(), TestError> {
    for pool in POOLS {
        let attacker = pool.receiver(ATTACKER_SEED)?;
        let payee = pool.receiver(PAYEE_SEED)?;
        let pay_to = address_of(&payee);
        let forged = forge(
            labelled_payment(pool, &attacker, &pay_to)?,
            &recipient_bytes(&attacker)?,
            &recipient_bytes(&payee)?,
        )?;
        assert_unproven(pool, &matched_zat(forged, &pay_to, PAID_ZAT));
    }
    Ok(())
}

#[test]
fn amount_that_the_note_commitment_contradicts_is_refused() -> Result<(), TestError> {
    for pool in POOLS {
        let payee = pool.receiver(PAYEE_SEED)?;
        let pay_to = address_of(&payee);
        let recipient = recipient_bytes(&payee)?;
        let forged = forge(
            labelled_payment(pool, &payee, &pay_to)?,
            &recipient_and_value(recipient, PAID_ZAT),
            &recipient_and_value(recipient, CLAIMED_ZAT),
        )?;
        assert_unproven(pool, &matched_zat(forged, &pay_to, CLAIMED_ZAT));
    }
    Ok(())
}

#[test]
fn labelled_output_without_its_note_seed_is_refused() -> Result<(), TestError> {
    for pool in POOLS {
        let payee = pool.receiver(PAYEE_SEED)?;
        let pay_to = address_of(&payee);
        let redactor = Redactor::new(labelled_payment(pool, &payee, &pay_to)?)
            .map_err(|err| format!("{err:?}"))?;
        let redacted = match pool {
            Pool::Sapling => redactor.redact_sapling_with(|mut bundle| {
                bundle.redact_outputs(|mut output| output.clear_rseed());
            }),
            Pool::Orchard => redactor.redact_orchard_with(|mut bundle| {
                bundle.redact_actions(|mut action| action.clear_output_rseed());
            }),
            Pool::Ironwood => redactor.redact_ironwood_with(|mut bundle| {
                bundle.redact_actions(|mut action| action.clear_output_rseed());
            }),
        }
        .finish();
        assert_unproven(pool, &matched_zat(redacted, &pay_to, PAID_ZAT));
    }
    Ok(())
}

fn assert_unproven(pool: Pool, outcome: &Result<u64, PcztSettlementError>) {
    assert!(
        matches!(
            outcome,
            Err(PcztSettlementError::PaymentNotVerifiable { reason })
                if reason.contains("does not prove its recipient and amount")
        ),
        "{pool:?}: {outcome:?}"
    );
}

#[test]
fn labelled_transparent_output_is_refused() -> Result<(), TestError> {
    let paid = BuilderZatoshis::from_u64(PAID_ZAT)?;
    let pczt = build_pczt(NU8_HEIGHT, |builder| {
        Ok(builder.add_transparent_output(&TransparentAddress::PublicKeyHash([9; 20]), paid)?)
    })?;
    assert_transparent_label_refused(pczt, |mut bundle, label| {
        bundle.update_output_with(0, |mut output| {
            output.set_user_address(label);
            Ok(())
        })
    })
}

#[test]
fn labelled_post_quantum_output_is_refused() -> Result<(), TestError> {
    let paid = BuilderZatoshis::from_u64(PAID_ZAT)?;
    let pczt = build_pczt(NU8_HEIGHT, |builder| {
        builder.propose_version::<Infallible>(TxVersion::V7)?;
        builder.add_transparent_pq_output(pq::Output::new(
            paid,
            pq::Scheme::BONSAI,
            pq::Commitment::from_body(&[3; 40]),
        ));
        Ok(())
    })?;
    assert_eq!(pczt.transparent().pq_outputs().len(), 1);
    assert_transparent_label_refused(pczt, |mut bundle, label| {
        bundle.update_pq_output_with(0, |mut output| {
            output.set_user_address(label);
            Ok(())
        })
    })
}

/// An unlabelled output counts for nothing, and labelling it refuses the PCZT.
fn assert_transparent_label_refused(
    pczt: Pczt,
    set_label: impl FnOnce(
        ::transparent::pczt::Updater<'_, BuilderZatoshis>,
        String,
    ) -> Result<(), ::transparent::pczt::UpdaterError>,
) -> Result<(), TestError> {
    let pay_to = address_of(&Pool::Ironwood.receiver(PAYEE_SEED)?);
    assert_eq!(matched_zat(pczt.clone(), &pay_to, PAID_ZAT)?, 0);

    let labelled = Updater::new(pczt)
        .map_err(|err| format!("{err:?}"))?
        .update_transparent_with(|bundle| set_label(bundle, pay_to.clone()))
        .map_err(|err| format!("{err:?}"))?
        .finish();
    let outcome = matched_zat(labelled, &pay_to, PAID_ZAT);
    assert!(
        matches!(
            &outcome,
            Err(PcztSettlementError::PaymentNotVerifiable { reason })
                if reason.contains("transparent labelled outputs")
        ),
        "{outcome:?}"
    );
    Ok(())
}
