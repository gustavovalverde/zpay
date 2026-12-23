//! Funds an in-process Testnet wallet with one spendable Ironwood note.
//!
//! The note goes to the wallet's own unified address in a synthetic compact
//! block, so the wallet finds it by trial decryption and can run the complete
//! propose, prove, sign, and extract sequence without a node.

use incrementalmerkletree::frontier::CommitmentTree;
use orchard::builder::{Builder, BundleType};
use orchard::bundle::BundleVersion;
use orchard::note_encryption::COMPACT_NOTE_SIZE;
use orchard::tree::{Anchor, MerkleHashOrchard};
use orchard::value::NoteValue;
use zally_core::{
    BlockHeight, CompactChainMetadata, CompactShieldedAction, CompactTransaction, Network, TxId,
};
use zally_testkit::{MockChainSource, MockCommitmentTrees};
use zally_wallet::Wallet;
use zcash_keys::address::Address;

type FundingError = Box<dyn std::error::Error>;

/// Blocks scanned after the funding block, enough for an untrusted note to be
/// spendable.
const CONFIRMING_BLOCK_COUNT: u32 = 12;
/// `z_gettreestate` encoding of an empty commitment-tree frontier.
const EMPTY_FRONTIER_BYTES: [u8; 3] = [0, 0, 0];

/// Mines an Ironwood note of `note_zat` to `unified_address` at `funding_height`
/// and syncs `wallet` until the note is spendable.
pub(crate) async fn fund_wallet(
    wallet: &Wallet,
    chain: &MockChainSource,
    unified_address: &str,
    funding_height: u32,
    note_zat: u64,
) -> Result<(), FundingError> {
    let actions = ironwood_actions_paying(unified_address, note_zat)?;
    let trees = commitment_trees_after(&actions)?;
    let chain_handle = chain.handle();
    chain_handle.mine_transactions(
        BlockHeight::from(funding_height),
        vec![CompactTransaction {
            index: 1,
            tx_id: TxId::from_bytes([0x77; 32]),
            fee_zat: None,
            sapling_spends: Vec::new(),
            sapling_outputs: Vec::new(),
            orchard_actions: Vec::new(),
            ironwood_actions: actions,
            transparent_inputs: Vec::new(),
            transparent_outputs: Vec::new(),
        }],
        trees,
    );
    // Each sync leaves a checkpoint at its last block, and a proposal anchors to
    // a checkpoint, so advance one block at a time.
    for height in funding_height..=funding_height + CONFIRMING_BLOCK_COUNT {
        chain_handle.advance_tip(BlockHeight::from(height));
        wallet.sync(chain).await?;
    }
    Ok(())
}

fn ironwood_actions_paying(
    unified_address: &str,
    note_zat: u64,
) -> Result<Vec<CompactShieldedAction>, FundingError> {
    let Some(Address::Unified(unified)) =
        Address::decode(&Network::Testnet.to_parameters(), unified_address)
    else {
        return Err("not a Testnet unified address".into());
    };
    let recipient = *unified
        .orchard()
        .ok_or("unified address has no Orchard receiver")?;
    let bundle_version = BundleVersion::ironwood_v3();
    let mut builder = Builder::new(
        BundleType::DEFAULT,
        bundle_version,
        bundle_version.default_flags(),
        Anchor::empty_tree(),
    )?;
    builder.add_output(None, recipient, NoteValue::from_raw(note_zat), [0; 512])?;
    let (bundle, _metadata) = builder
        .build::<i64>(rand::rng())?
        .ok_or("the builder produced no bundle")?;
    bundle
        .actions()
        .iter()
        .map(|action| {
            Ok(CompactShieldedAction {
                nullifier_bytes: action.nullifier().to_bytes(),
                commitment_bytes: action.cmx().to_bytes(),
                ephemeral_key_bytes: action.encrypted_note().epk_bytes,
                ciphertext_bytes: action.encrypted_note().enc_ciphertext.0[..COMPACT_NOTE_SIZE]
                    .try_into()?,
            })
        })
        .collect()
}

fn commitment_trees_after(
    actions: &[CompactShieldedAction],
) -> Result<MockCommitmentTrees, FundingError> {
    let mut tree = CommitmentTree::<MerkleHashOrchard, 32>::empty();
    for action in actions {
        let leaf = Option::from(MerkleHashOrchard::from_bytes(&action.commitment_bytes))
            .ok_or("note commitment is not canonical")?;
        tree.append(leaf).map_err(|()| "commitment tree is full")?;
    }
    let mut ironwood_frontier_bytes = Vec::new();
    zcash_primitives::merkle_tree::write_commitment_tree(&tree, &mut ironwood_frontier_bytes)?;
    Ok(MockCommitmentTrees {
        sapling_frontier_bytes: EMPTY_FRONTIER_BYTES.to_vec(),
        orchard_frontier_bytes: EMPTY_FRONTIER_BYTES.to_vec(),
        ironwood_frontier_bytes,
        chain_metadata: CompactChainMetadata {
            sapling_commitment_tree_size: 0,
            orchard_commitment_tree_size: 0,
            ironwood_commitment_tree_size: u32::try_from(actions.len())?,
        },
    })
}
