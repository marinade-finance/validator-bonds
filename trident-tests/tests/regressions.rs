//! Deterministic cases: malformed or out-of-range inputs are rejected, pause blocks claims.
//! Run from `trident-tests/`: `cargo test --release` (needs `target/deploy/validator_bonds.so`).

use solana_stake_interface::state::Lockup;
use trident_fuzz::fuzzing::*;
use validator_bonds_fuzz::ix::*;
use validator_bonds_fuzz::merkle::{Leaf, Tree};
use validator_bonds_fuzz::state::*;
use validator_bonds_fuzz::world::{World, SOL};

fn env() -> (Trident, World) {
    let mut t = Trident::default();
    let mut w = World::empty(&t);
    w.setup(&mut t, 4);
    assert!(w.init_config(&mut t).ok);
    for vi in 0..3 {
        let v = w.votes[vi].clone();
        let a = InitBondArgs {
            bond_authority: w.actors[2 + vi],
            cpmpe: 0,
            max_stake_wanted: 0,
        };
        assert!(
            w.exec(
                &mut t,
                "init_bond",
                init_bond(w.config, v.vote, Some(v.identity), v.bond, w.payer, &a)
            )
            .ok
        );
    }
    (t, w)
}

fn vote_junk(t: &mut Trident, len: usize) -> Pubkey {
    let k = t.random_pubkey();
    t.set_account_custom(&k, &AccountSharedData::new(10 * SOL, len, &VOTE_PROGRAM));
    k
}

/// A vote-program-owned account that is too short to hold a validator identity.
#[test]
fn short_vote_account_is_rejected() {
    let (mut t, mut w) = env();
    for len in [0usize, 1, 3, 4, 35] {
        let vote = vote_junk(&mut t, len);
        let bond = bond_address(&w.config, &vote);
        let a = InitBondArgs {
            bond_authority: w.admin,
            cpmpe: 0,
            max_stake_wanted: 0,
        };
        let e = w.exec(
            &mut t,
            "init_bond",
            init_bond(w.config, vote, None, bond, w.payer, &a),
        );
        assert!(!e.ok, "len {len}: junk vote account must not create a bond");
    }
}

const PAUSED_CODE: u32 = 6054;

/// Fails with exactly `code`.
fn assert_fails_with(e: &validator_bonds_fuzz::world::Exec, code: u32) {
    assert!(!e.ok, "expected failure {code}, got success");
    assert_eq!(e.code, Some(code), "{} {}", e.err, e.logs);
}

/// The transaction fails (an abort counts); `World::exec` checks that a failed transaction
/// leaves every account untouched.
fn assert_rejected(e: &validator_bonds_fuzz::world::Exec) {
    assert!(!e.ok, "expected the transaction to be rejected");
}

/// Stake funded to the bond of vote account 0.
fn funded_stake(t: &mut Trident, w: &mut World, lamports_delegated: u64) -> Pubkey {
    w.ensure_funded_stake(t, 0, lamports_delegated)
        .expect("fund_bond")
}

struct Settle {
    addr: Pubkey,
    leaves: Vec<Leaf>,
    tree: Tree,
    dest: Vec<Pubkey>,
}

fn settlement(t: &mut Trident, w: &mut World, claims: &[u64], max_total: Option<u64>) -> Settle {
    let epoch = t.get_sysvar::<solana_sdk::clock::Clock>().epoch;
    let mut leaves = vec![];
    let mut dest = vec![];
    for (i, c) in claims.iter().enumerate() {
        let (staker, withdrawer) = (t.random_pubkey(), t.random_pubkey());
        leaves.push(Leaf {
            staker,
            withdrawer,
            claim: *c,
            index: i as u64,
        });
        let d = t.random_pubkey();
        t.set_account_custom(
            &d,
            &make_stake(
                None,
                staker,
                withdrawer,
                Lockup::default(),
                0,
                0,
                Activation::Active,
                epoch,
            ),
        );
        dest.push(d);
    }
    let tree = Tree::new(&leaves);
    let args = InitSettlementArgs {
        merkle_root: tree.root(),
        max_total_claim: max_total.unwrap_or(claims.iter().sum()),
        max_merkle_nodes: claims.len() as u64,
        rent_collector: w.admin,
        epoch,
    };
    let v = w.votes[0].clone();
    let ix = init_settlement(w.config, v.bond, w.operator, w.payer, &args);
    assert!(w.exec(t, "init_settlement", ix).ok);
    Settle {
        addr: settlement_address(&v.bond, &args.merkle_root, epoch),
        leaves,
        tree,
        dest,
    }
}

fn fund(
    t: &mut Trident,
    w: &mut World,
    s: &Settle,
    stake: Pubkey,
) -> validator_bonds_fuzz::world::Exec {
    let v = w.votes[0].clone();
    let split = t.random_pubkey();
    let ix = fund_settlement(
        w.config, v.bond, v.vote, s.addr, w.operator, stake, split, w.payer,
    );
    w.exec(t, "fund_settlement", ix)
}

fn claim(
    t: &mut Trident,
    w: &mut World,
    s: &Settle,
    i: usize,
    stake_from: Pubkey,
) -> validator_bonds_fuzz::world::Exec {
    let l = &s.leaves[i];
    let a = ClaimSettlementV2Args {
        proof: s.tree.proof(i),
        tree_node_hash: l.node_hash(),
        stake_account_staker: l.staker,
        stake_account_withdrawer: l.withdrawer,
        claim: l.claim,
        index: l.index,
    };
    let ix = claim_settlement_v2(
        w.config,
        w.votes[0].bond,
        s.addr,
        stake_from,
        s.dest[i],
        None,
        None,
        &a,
    );
    w.exec(t, "claim_settlement_v2", ix)
}

fn next_epoch(t: &mut Trident) {
    let c = t.get_sysvar::<solana_sdk::clock::Clock>();
    t.warp_to_epoch(c.epoch + 1);
    // past the longest settlement claiming delay `World::init_config` picks (3000 slots)
    t.warp_to_slot(c.slot + 4000);
}

#[test]
fn init_bond_product_type_mismatch_is_rejected() {
    let (mut t, mut w) = env();
    let v = w.votes[0].clone();
    let a = InitBondProductArgs {
        product_type: ProductType::Commission,
        config_data: ProductTypeConfig::Custom(vec![1]),
    };
    let product = bond_product_address(&v.bond, &a.product_type.seed());
    let e = w.exec(
        &mut t,
        "init_bond_product",
        init_bond_product(
            w.config,
            v.bond,
            v.vote,
            product,
            Some(w.actors[2]),
            w.payer,
            &a,
        ),
    );
    assert_rejected(&e);
}

/// A custom product name above the 32 byte seed limit has no PDA.
#[test]
fn init_bond_product_long_custom_name_is_rejected() {
    let (mut t, mut w) = env();
    let v = w.votes[0].clone();
    let a = InitBondProductArgs {
        product_type: ProductType::Custom("x".repeat(33)),
        config_data: ProductTypeConfig::Custom(vec![1]),
    };
    // a name above the 32 byte seed limit has no PDA: any address is wrong
    let product = t.random_pubkey();
    let e = w.exec(
        &mut t,
        "init_bond_product",
        init_bond_product(
            w.config,
            v.bond,
            v.vote,
            product,
            Some(w.actors[2]),
            w.payer,
            &a,
        ),
    );
    assert_rejected(&e);
}

#[test]
fn fund_settlement_with_stake_below_minimum_is_rejected() {
    let (mut t, mut w) = env();
    let stake = funded_stake(&mut t, &mut w, SOL / 5); // below the 1 SOL minimum stake
    let s = settlement(&mut t, &mut w, &[SOL / 10], None);
    assert_rejected(&fund(&mut t, &mut w, &s, stake));
}

/// The stake funded to settlement `s`.
fn settlement_stake(t: &mut Trident, w: &World, s: &Settle) -> Pubkey {
    let sauth = settlement_staker_authority(&s.addr);
    *w.stakes
        .iter()
        .find(|k| {
            stake_meta(&t.get_account(k))
                .map(|m| m.authorized.staker == sauth)
                .unwrap_or(false)
        })
        .unwrap()
}

#[test]
fn claim_with_overflowing_amount_is_rejected() {
    let (mut t, mut w) = env();
    let stake = funded_stake(&mut t, &mut w, 10 * SOL);
    let s = settlement(&mut t, &mut w, &[SOL / 10, SOL / 10], None);
    assert!(fund(&mut t, &mut w, &s, stake).ok);
    next_epoch(&mut t);
    let from = settlement_stake(&mut t, &w, &s);
    let e = claim(&mut t, &mut w, &s, 0, from);
    assert!(e.ok, "{} {}", e.err, e.logs);
    // lamports_claimed > 0 now; a u64::MAX claim for the other leaf must not go through
    let mut l = s.leaves[1].clone();
    l.claim = u64::MAX;
    let a = ClaimSettlementV2Args {
        proof: vec![],
        tree_node_hash: l.node_hash(),
        stake_account_staker: l.staker,
        stake_account_withdrawer: l.withdrawer,
        claim: u64::MAX,
        index: 1,
    };
    let ix = claim_settlement_v2(
        w.config,
        w.votes[0].bond,
        s.addr,
        from,
        s.dest[1],
        None,
        None,
        &a,
    );
    assert_rejected(&w.exec(&mut t, "claim_settlement_v2", ix));
}

/// Paused config blocks claims even with a valid proof.
#[test]
fn paused_blocks_claims() {
    let (mut t, mut w) = env();
    let stake = funded_stake(&mut t, &mut w, 10 * SOL);
    let s = settlement(&mut t, &mut w, &[SOL / 10], None);
    assert!(fund(&mut t, &mut w, &s, stake).ok);
    next_epoch(&mut t);
    let pause = w.admin;
    assert!(
        w.exec(&mut t, "emergency_pause", emergency_pause(w.config, pause))
            .ok
    );
    let from = settlement_stake(&mut t, &w, &s);
    assert_fails_with(&claim(&mut t, &mut w, &s, 0, from), PAUSED_CODE);
}

const NO_EXCESS_CODE: u32 = 6083;
const WRONG_DELEGATION_CODE: u32 = 6020;
const WRONG_WITHDRAWER_CODE: u32 = 6012;

/// Adds `lamports` to the bond account of vote account `vi`, as a stray transfer would.
fn send_to_bond(t: &mut Trident, w: &World, vi: usize, lamports: u64) {
    let bond = w.votes[vi].bond;
    let mut acc = t.get_account(&bond);
    acc.set_lamports(acc.lamports() + lamports);
    t.set_account_custom(&bond, &acc);
}

/// refund_bond_balance moves exactly the lamports above rent exempt onto the funded stake, and nothing more.
#[test]
fn refund_bond_balance_moves_exactly_the_excess() {
    let (mut t, mut w) = env();
    let stake = funded_stake(&mut t, &mut w, 10 * SOL);
    let bond = w.votes[0].bond;
    let refund = refund_bond_balance(w.config, bond, stake);
    assert_fails_with(
        &w.exec(&mut t, "refund_bond_balance", refund.clone()),
        NO_EXCESS_CODE,
    );

    let (bond_rent, stake_before) = (
        t.get_account(&bond).lamports(),
        t.get_account(&stake).lamports(),
    );
    let stray = 3 * SOL + 7;
    send_to_bond(&mut t, &w, 0, stray);
    let e = w.exec(&mut t, "refund_bond_balance", refund.clone());
    assert!(e.ok, "{} {}", e.err, e.logs);
    assert_eq!(t.get_account(&bond).lamports(), bond_rent);
    assert_eq!(t.get_account(&stake).lamports(), stake_before + stray);
    assert_fails_with(
        &w.exec(&mut t, "refund_bond_balance", refund),
        NO_EXCESS_CODE,
    );
}

/// The excess goes only to a stake the bonds authority holds for this bond.
#[test]
fn refund_bond_balance_needs_a_stake_funded_to_the_bond() {
    let (mut t, mut w) = env();
    send_to_bond(&mut t, &w, 0, SOL);
    let bond = w.votes[0].bond;
    let other_bond = w
        .ensure_funded_stake(&mut t, 1, 10 * SOL)
        .expect("fund_bond");
    let e = w.exec(
        &mut t,
        "refund_bond_balance",
        refund_bond_balance(w.config, bond, other_bond),
    );
    assert_fails_with(&e, WRONG_DELEGATION_CODE);
    let owner = t.random_pubkey();
    let not_funded = w.new_owned_stake(&mut t, Some(0), owner, 10 * SOL, Activation::Active);
    let e = w.exec(
        &mut t,
        "refund_bond_balance",
        refund_bond_balance(w.config, bond, not_funded),
    );
    assert_fails_with(&e, WRONG_WITHDRAWER_CODE);
}

/// A stake whose withdrawer is the bond account is handed to the bonds authority.
#[test]
fn fund_bond_self_owned_hands_stake_to_bonds_authority() {
    let (mut t, mut w) = env();
    let bond = w.votes[0].bond;
    let stake = w.new_owned_stake(&mut t, Some(0), bond, 10 * SOL, Activation::Active);
    let e = w.exec(
        &mut t,
        "fund_bond_self_owned",
        fund_bond_self_owned(w.config, bond, stake),
    );
    assert!(e.ok, "{:?}", e.code);
    let m = stake_meta(&e.post.get(&stake)).unwrap();
    assert_eq!(m.authorized.staker, w.bonds_pda());
    assert_eq!(m.authorized.withdrawer, w.bonds_pda());
    assert_eq!(e.post.lamports(&stake), e.pre.lamports(&stake));
}

/// The program signs only as the bond the stake's withdrawer names.
#[test]
fn fund_bond_self_owned_rejects_stake_of_another_bond() {
    let (mut t, mut w) = env();
    let other_bond = w.votes[1].bond;
    let stake = w.new_owned_stake(&mut t, Some(0), other_bond, 10 * SOL, Activation::Active);
    let e = w.exec(
        &mut t,
        "fund_bond_self_owned",
        fund_bond_self_owned(w.config, w.votes[0].bond, stake),
    );
    assert_fails_with(&e, WRONG_WITHDRAWER_CODE);
    let e = w.exec(
        &mut t,
        "fund_bond_self_owned",
        fund_bond_self_owned(w.config, other_bond, stake),
    );
    assert_fails_with(&e, WRONG_DELEGATION_CODE);
}
