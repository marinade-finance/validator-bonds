use snapshot_parser::stake_meta::StakeMetaCollection;
use solana_sdk::pubkey;
use solana_sdk::pubkey::Pubkey;
use validator_bonds::constants::MARINADE_LIQUID_STAKE_WITHDRAW_AUTHORITY;

/// Staker authority of the Marinade liquid staking stake accounts.
pub const MARINADE_LIQUID_STAKER_AUTHORITY: Pubkey =
    pubkey!("4bZ6o3eUUNXhKuqjdCnCoPAoLgWiuLYixKaxoa8PpiKk");

/// A stake account with the Marinade liquid staker authority but another withdraw authority.
///
/// The liquid program holds both authorities of its stake accounts, so liquid stake is counted only
/// together with the liquid withdraw authority.
pub fn is_foreign_liquid_stake(stake_authority: &Pubkey, withdraw_authority: &Pubkey) -> bool {
    *stake_authority == MARINADE_LIQUID_STAKER_AUTHORITY
        && *withdraw_authority != MARINADE_LIQUID_STAKE_WITHDRAW_AUTHORITY
}

/// The collection without foreign liquid stake (`is_foreign_liquid_stake`), and the addresses of
/// the stake accounts left out.
pub fn without_foreign_liquid_stake(
    collection: &StakeMetaCollection,
) -> (StakeMetaCollection, Vec<Pubkey>) {
    let (foreign, kept): (Vec<_>, Vec<_>) =
        collection.stake_metas.iter().cloned().partition(|meta| {
            is_foreign_liquid_stake(&meta.stake_authority, &meta.withdraw_authority)
        });
    (
        StakeMetaCollection {
            epoch: collection.epoch,
            slot: collection.slot,
            stake_metas: kept,
        },
        foreign.into_iter().map(|meta| meta.pubkey).collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use settlement_common::stake_meta_index::StakeMetaIndex;
    use snapshot_parser::stake_meta::StakeMeta;

    fn stake_meta(stake_authority: Pubkey, withdraw_authority: Pubkey) -> StakeMeta {
        StakeMeta {
            pubkey: Pubkey::new_unique(),
            balance_lamports: 10_000_000_000,
            active_delegation_lamports: 10_000_000_000,
            activating_delegation_lamports: 0,
            deactivating_delegation_lamports: 0,
            validator: Some(Pubkey::new_from_array([3; 32])),
            stake_authority,
            withdraw_authority,
        }
    }

    #[test]
    fn liquid_staker_counts_only_with_the_liquid_withdrawer() {
        assert!(!is_foreign_liquid_stake(
            &MARINADE_LIQUID_STAKER_AUTHORITY,
            &MARINADE_LIQUID_STAKE_WITHDRAW_AUTHORITY
        ));
        assert!(is_foreign_liquid_stake(
            &MARINADE_LIQUID_STAKER_AUTHORITY,
            &Pubkey::new_unique()
        ));
        // other stakers are not affected, e.g. native staking pairs any withdrawer with its staker
        assert!(!is_foreign_liquid_stake(
            &Pubkey::new_unique(),
            &Pubkey::new_unique()
        ));
    }

    #[test]
    fn foreign_liquid_stake_is_left_out_of_the_collection() {
        let native_staker = Pubkey::new_unique();
        let liquid = stake_meta(
            MARINADE_LIQUID_STAKER_AUTHORITY,
            MARINADE_LIQUID_STAKE_WITHDRAW_AUTHORITY,
        );
        let foreign = stake_meta(MARINADE_LIQUID_STAKER_AUTHORITY, Pubkey::new_unique());
        let native = stake_meta(native_staker, Pubkey::new_unique());
        let collection = StakeMetaCollection {
            epoch: 900,
            slot: 1234,
            stake_metas: vec![liquid.clone(), foreign.clone(), native.clone()],
        };

        let (kept, left_out) = without_foreign_liquid_stake(&collection);

        assert_eq!(left_out, vec![foreign.pubkey]);
        assert_eq!(kept.epoch, 900);
        assert_eq!(kept.slot, 1234);
        assert_eq!(kept.stake_metas, vec![liquid.clone(), native]);

        // the settlement generators read stake through the index: the foreign liquid stake is gone
        let index = StakeMetaIndex::new(&kept);
        let liquid_stake: u64 = index
            .iter_grouped_stake_metas(&Pubkey::new_from_array([3; 32]))
            .into_iter()
            .flatten()
            .filter(|((_, staker), _)| **staker == MARINADE_LIQUID_STAKER_AUTHORITY)
            .flat_map(|(_, metas)| metas.iter().map(|m| m.active_delegation_lamports))
            .sum();
        assert_eq!(liquid_stake, liquid.active_delegation_lamports);
    }
}
