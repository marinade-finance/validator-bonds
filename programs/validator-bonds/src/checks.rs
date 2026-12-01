use crate::constants::{MARINADE_LIQUID_PROGRAM_ID, MARINADE_LIQUID_STATE};
use crate::error::ErrorCode;
use crate::state::bond::Bond;
use crate::utils::{parse_state_stake_list_meta, stake_list_contains};
use anchor_lang::prelude::*;
use anchor_lang::prelude::{msg, Pubkey};
use anchor_lang::require_keys_eq;
use anchor_lang::solana_program::clock::Epoch;
use anchor_lang::solana_program::system_program::ID as system_program_id;
use anchor_spl::stake::StakeAccount;
use solana_sdk_ids::vote::id as vote_program_id;
use solana_stake_interface::program::ID as stake_program_id;
use solana_stake_interface::stake_history::StakeHistoryEntry;
use solana_stake_interface::state::{Delegation, Meta, Stake, StakeStateV2};
use std::ops::Deref;

/// Verification the stake account is listed in the Marinade liquid stake list read from the State
pub fn check_marinade_liquid_stake_list_member(
    state: Option<&UncheckedAccount>,
    stake_list: Option<&UncheckedAccount>,
    stake_account_to: &Pubkey,
) -> Result<()> {
    let (state, stake_list) = state
        .zip(stake_list)
        .ok_or(ErrorCode::MarinadeLiquidAccountsMissing)?;
    require_keys_eq!(
        state.key(),
        MARINADE_LIQUID_STATE,
        ErrorCode::InvalidMarinadeLiquidAccount
    );
    require_keys_eq!(
        *state.owner,
        MARINADE_LIQUID_PROGRAM_ID,
        ErrorCode::InvalidMarinadeLiquidAccount
    );
    let meta = parse_state_stake_list_meta(&state.try_borrow_data()?)?;
    require_keys_eq!(
        stake_list.key(),
        meta.account,
        ErrorCode::InvalidMarinadeLiquidAccount
    );
    require_keys_eq!(
        *stake_list.owner,
        MARINADE_LIQUID_PROGRAM_ID,
        ErrorCode::InvalidMarinadeLiquidAccount
    );
    require!(
        stake_list_contains(&stake_list.try_borrow_data()?, &meta, stake_account_to)?,
        ErrorCode::StakeAccountNotInMarinadeLiquidStakeList
    );
    Ok(())
}

/// Verification the account is owned by vote program + matching validator identity
pub fn check_vote_account_validator_identity(
    vote_account: &UncheckedAccount,
    expected_validator_identity: &Pubkey,
) -> Result<()> {
    // https://github.com/anza-xyz/solana-sdk/blob/vote-interface%40v5.1.1/vote-interface/src/state/vote_state_versions.rs#L18
    let node_pubkey = get_validator_vote_account_validator_identity(vote_account)?;
    require_keys_eq!(
        *expected_validator_identity,
        node_pubkey,
        ErrorCode::VoteAccountValidatorIdentityMismatch
    );
    Ok(())
}

pub fn get_validator_vote_account_validator_identity(
    vote_account: &UncheckedAccount,
) -> Result<Pubkey> {
    get_from_validator_vote_account(vote_account, 4, "validator identity")
}

pub fn get_validator_vote_account_authorized_withdrawer(
    vote_account: &UncheckedAccount,
) -> Result<Pubkey> {
    get_from_validator_vote_account(vote_account, 36, "authorized withdrawer")
}

fn get_from_validator_vote_account(
    vote_account: &UncheckedAccount,
    byte_position: usize,
    pubkey_name: &str,
) -> Result<Pubkey> {
    require_keys_eq!(
        *vote_account.owner,
        vote_program_id(),
        ErrorCode::InvalidVoteAccountProgramId
    );
    let validator_vote_data = &vote_account.data.borrow()[..];

    // verification if the vote account data type is known one
    // from the slice of the first 4 bytes getting the uint number that can be checked
    let type_slice: [u8; 4] = validator_vote_data
        .get(0..4)
        .and_then(|slice| slice.try_into().ok())
        .ok_or_else(|| {
            msg!(
                "Cannot get vote account type of address {} data of length {}",
                vote_account.key,
                validator_vote_data.len()
            );
            error!(ErrorCode::FailedToDeserializeVoteAccount)
                .with_values(("vote_account", vote_account.key()))
        })?;
    // V1-V4: https://github.com/anza-xyz/solana-sdk/blob/master/vote-interface/src/state/vote_state_versions.rs#L18
    // known state versions are: 0 (V1), 1 (V2), 2 (V3/Current), 3 (V4, SIMD-0185)
    let vote_state_type = u32::from_le_bytes(type_slice);
    if vote_state_type > 3 {
        msg!(
            "Invalid vote account {} data type: {}",
            vote_account.key,
            vote_state_type,
        );
        return Err(error!(ErrorCode::InvalidVoteAccountType)
            .with_values(("vote_account", vote_account.key())));
    }

    // let's find position of the pubkey within the vote state account data
    // V1-V2: https://github.com/solana-labs/solana/blob/v1.17.10/sdk/program/src/vote/state/mod.rs#L290 (deprecated)
    // V3-V4: https://github.com/anza-xyz/agave/blob/v3.1.9/programs/vote/src/vote_state/handler.rs#L649
    // V4 (SIMD-0185): node_pubkey at offset 4, authorized_withdrawer at offset 36 (same layout as V3)
    if byte_position < 4 || validator_vote_data.len() < byte_position + 32 {
        msg!(
            "Cannot get {} from vote account {} data",
            pubkey_name,
            vote_account.key,
        );
        return Err(ErrorCode::FailedToDeserializeVoteAccount.into());
    }
    let pubkey_slice: [u8; 32] = validator_vote_data[byte_position..byte_position + 32]
        .try_into()
        .map_err(|err| {
            msg!(
                "Cannot get {} from vote account {} data: {:?}",
                pubkey_name,
                vote_account.key,
                err
            );
            error!(ErrorCode::FailedToDeserializeVoteAccount)
                .with_values(("vote_account", vote_account.key()))
        })?;
    Ok(Pubkey::from(pubkey_slice))
}

/// Bond account change is permitted to bond authority or validator vote account owner
pub fn check_bond_authority(
    authority: &Pubkey,
    bond_account: &Bond,
    vote_account: &UncheckedAccount,
) -> bool {
    if authority == &bond_account.authority.key() {
        true
    } else {
        check_vote_account_validator_identity(vote_account, authority).is_ok_and(|_| true)
    }
}

/// Check if the stake account is delegated to the right validator
pub fn check_stake_valid_delegation(
    stake_account: &StakeAccount,
    vote_account: &Pubkey,
) -> Result<Delegation> {
    if let Some(delegation) = get_delegation(stake_account)? {
        require_keys_eq!(
            delegation.voter_pubkey,
            *vote_account,
            ErrorCode::BondStakeWrongDelegation
        );
        Ok(delegation)
    } else {
        msg!(
            "Stake account is not delegated: {:?}",
            stake_account.deref()
        );
        err!(ErrorCode::StakeNotDelegated)
    }
}

/// the StakeAccount::delegation could be used, but we want to verify
/// the state of the stake account that is generally expected for the protocol
pub fn get_delegation(stake_account: &StakeAccount) -> Result<Option<Delegation>> {
    let stake_state = stake_account.deref();
    match stake_state {
        StakeStateV2::Initialized(_meta) => Ok(None),
        StakeStateV2::Stake(_, stake, _) => Ok(Some(stake.delegation)),
        _ => Err(error!(ErrorCode::WrongStakeAccountState)
            .with_values(("stake_account", format!("{stake_state:?}")))),
    }
}

pub fn check_stake_is_initialized_with_withdrawer_authority(
    stake_account: &StakeAccount,
    authority: &Pubkey,
    stake_account_attribute_name: &str,
) -> Result<Meta> {
    let stake_meta = stake_account.meta().ok_or(
        error!(ErrorCode::UninitializedStake).with_account_name(stake_account_attribute_name),
    )?;
    if stake_meta.authorized.withdrawer != *authority {
        return Err(error!(ErrorCode::WrongStakeAccountWithdrawer)
            .with_account_name(stake_account_attribute_name)
            .with_pubkeys((stake_meta.authorized.withdrawer, *authority)));
    }
    Ok(stake_meta)
}

pub fn check_stake_is_not_locked(
    stake_account: &StakeAccount,
    clock: &Clock,
    stake_account_attribute_name: &str,
) -> Result<()> {
    if let Some(stake_lockup) = stake_account.lockup() {
        if stake_lockup.is_in_force(clock, None) {
            msg!("Stake account is locked: {:?}", stake_account.deref());
            return Err(
                error!(ErrorCode::StakeLockedUp).with_account_name(stake_account_attribute_name)
            );
        }
    }
    Ok(())
}

/// Verification of the stake account state that's
///   - stake account is delegated
///   - stake state is either activating or activated
// See https://github.com/marinade-finance/native-staking/blob/a8c7d5f/bot/src/utils/stakes.rs#L66-L87
pub fn check_stake_exist_and_activating_or_activated(
    stake_account: &StakeAccount,
    epoch: Epoch,
    stake_history: &StakeHistory,
) -> Result<Stake> {
    if let Some(stake) = stake_account.stake() {
        let StakeHistoryEntry {
            effective,
            activating,
            deactivating,
        } = stake
            .delegation
            // `None` selects the legacy 25% rate, but the verdict below is the same under either:
            // warmup keeps `effective + activating` whole, cooldown rejects on one clause or the other.
            .stake_activating_and_deactivating(epoch, stake_history, None);
        if (effective == 0 && activating == 0) || deactivating > 0 {
            msg!(
                "Stake account is neither activating nor activated: {:?}",
                stake_account.deref()
            );
            return Err(
                error!(ErrorCode::NoStakeOrNotActivatingOrActivated).with_values((
                    "effective/activating/deactivating",
                    format!("{effective}/{activating}/{deactivating}"),
                )),
            );
        }
        Ok(stake)
    } else {
        msg!(
            "Stake account is not delegated: {:?}",
            stake_account.deref()
        );
        err!(ErrorCode::StakeNotDelegated)
    }
}

pub fn deserialize_stake_account(account: &UncheckedAccount) -> Result<StakeAccount> {
    require_keys_eq!(
        *account.owner,
        stake_program_id,
        ErrorCode::InvalidStakeAccountProgramId
    );
    if account.try_lamports()? == 0 {
        return Err(ErrorCode::InvalidStakeAccountState.into());
    }
    let stake_state = account.try_borrow_data()?;
    StakeAccount::try_deserialize(&mut stake_state.as_ref())
}

// Verification that the account is closed (owned by system program)
// An attacker can dust the address with 1 lamport, making the check fail
// and causing reset_stake and withdraw_stake to revert, blocking the stake recovery.
pub fn is_closed(account: &UncheckedAccount) -> bool {
    account.owner == &system_program_id
}

// The stake program delegates only to a vote-owned account whose version tag is not 0.
pub fn is_vote_account_delegatable(vote_account: &UncheckedAccount) -> bool {
    if vote_account.owner != &vote_program_id() {
        return false;
    }
    match vote_account.try_borrow_data() {
        Ok(data) if data.len() >= 4 => {
            u32::from_le_bytes([data[0], data[1], data[2], data[3]]) != 0
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anchor_lang::prelude::{AccountInfo, Clock, Pubkey, UncheckedAccount};
    use solana_stake_interface::stake_flags::StakeFlags;
    use solana_stake_interface::state::{Authorized, Lockup, Stake, StakeStateV2};
    use solana_vote_interface::state::{VoteInit, VoteStateV3, VoteStateVersions};
    use std::ops::DerefMut;

    fn test_bond_with_authority(authority: Pubkey) -> Bond {
        Bond {
            config: Pubkey::default(),
            vote_account: Pubkey::default(),
            authority,
            cpmpe: 0,
            bump: 0,
            max_stake_wanted: 0,
            reserved: [0; 134],
        }
    }

    fn delegatable(owner: &Pubkey, mut data: Vec<u8>) -> bool {
        let key = Pubkey::new_unique();
        let mut lamports = 10000_u64;
        let account = AccountInfo::new(
            &key,
            false,
            true,
            &mut lamports,
            data.deref_mut(),
            owner,
            false,
        );
        is_vote_account_delegatable(&UncheckedAccount::try_from(&account))
    }

    #[test]
    pub fn vote_account_delegatable_check() {
        let vote = vote_program_id();
        let (_, v3_data) = get_vote_account_data();
        let (_, _, v4_data) = get_vote_account_v4_data();

        assert!(delegatable(&vote, v3_data.clone()));
        assert!(delegatable(&vote, v4_data));
        assert!(!delegatable(&vote, vec![0u8; 3762]));
        assert!(!delegatable(&vote, vec![]));
        assert!(!delegatable(&vote, vec![0, 0, 0]));
        assert!(delegatable(&vote, vec![1, 0, 0, 0]));
        assert!(!delegatable(&system_program_id, v3_data.clone()));
        assert!(!delegatable(&Pubkey::new_unique(), v3_data));
    }

    #[test]
    pub fn validator_vote_account_short_data_check() {
        for mut data in [vec![], vec![1u8, 0, 0]] {
            let key = Pubkey::new_unique();
            let owner = vote_program_id();
            let mut lamports = 10000_u64;
            let account = AccountInfo::new(
                &key,
                false,
                true,
                &mut lamports,
                data.deref_mut(),
                &owner,
                false,
            );
            assert_eq!(
                get_validator_vote_account_validator_identity(&UncheckedAccount::try_from(
                    &account
                )),
                Err(ErrorCode::FailedToDeserializeVoteAccount.into())
            );
        }
    }

    #[test]
    pub fn validator_vote_account_owner_check() {
        let (vote_init, mut serialized_data) = get_vote_account_data();
        let mut lamports = 10000_u64;
        let account_key = Pubkey::new_unique();
        let wrong_owner = Pubkey::new_unique();
        let account = AccountInfo::new(
            &account_key,
            false,
            true,
            &mut lamports,
            serialized_data.deref_mut(),
            &wrong_owner,
            false,
        );
        let wrong_owner_account = UncheckedAccount::try_from(&account);
        assert_eq!(
            check_vote_account_validator_identity(
                &wrong_owner_account,
                &vote_init.authorized_voter,
            ),
            Err(ErrorCode::InvalidVoteAccountProgramId.into())
        );

        let owner = vote_program_id();
        let account = AccountInfo::new(
            &account_key,
            false,
            true,
            &mut lamports,
            serialized_data.deref_mut(),
            &owner,
            false,
        );
        let unchecked_account = UncheckedAccount::try_from(&account);

        check_vote_account_validator_identity(&unchecked_account, &vote_init.node_pubkey).unwrap();
        assert_eq!(
            check_vote_account_validator_identity(&unchecked_account, &Pubkey::default(),),
            Err(ErrorCode::VoteAccountValidatorIdentityMismatch.into())
        );
        assert_eq!(
            check_vote_account_validator_identity(&unchecked_account, &Pubkey::default(),),
            Err(ErrorCode::VoteAccountValidatorIdentityMismatch.into())
        );
    }

    #[test]
    pub fn bond_change_permitted_check() {
        let (vote_init, mut serialized_data) = get_vote_account_data();
        let mut lamports = 10000_u64;
        let account_key = Pubkey::new_unique();
        let owner = vote_program_id();
        let account = AccountInfo::new(
            &account_key,
            false,
            true,
            &mut lamports,
            serialized_data.deref_mut(),
            &owner,
            false,
        );
        let unchecked_account = UncheckedAccount::try_from(&account);

        let bond_authority = Pubkey::new_unique();
        assert!(check_bond_authority(
            &bond_authority,
            &test_bond_with_authority(bond_authority),
            &unchecked_account,
        ));
        assert!(check_bond_authority(
            &vote_init.node_pubkey,
            &test_bond_with_authority(bond_authority),
            &unchecked_account,
        ));
        assert!(!check_bond_authority(
            &Pubkey::new_unique(),
            &test_bond_with_authority(bond_authority),
            &unchecked_account,
        ));
    }

    #[test]
    pub fn stake_valid_delegation_check() {
        let uninitialized_stake_account = get_stake_account(StakeStateV2::Uninitialized);
        assert_eq!(
            check_stake_valid_delegation(&uninitialized_stake_account, &Pubkey::default()),
            Err(ErrorCode::WrongStakeAccountState.into())
        );

        let initialized_stake_account =
            get_stake_account(StakeStateV2::Initialized(Meta::default()));
        assert_eq!(
            check_stake_valid_delegation(&initialized_stake_account, &Pubkey::default()),
            Err(ErrorCode::StakeNotDelegated.into())
        );

        let rewards_pool_stake_account = get_stake_account(StakeStateV2::RewardsPool);
        assert_eq!(
            check_stake_valid_delegation(&rewards_pool_stake_account, &Pubkey::default()),
            Err(ErrorCode::WrongStakeAccountState.into())
        );

        let default_delegated_stake_account = get_stake_account(StakeStateV2::Stake(
            Meta::default(),
            Stake::default(),
            StakeFlags::empty(),
        ));
        assert_eq!(
            check_stake_valid_delegation(&default_delegated_stake_account, &Pubkey::default()),
            Ok(Delegation::default())
        );

        // correct delegation
        let vote_account = Pubkey::new_unique();
        let delegated_stake_account = get_delegated_stake_account(Some(vote_account), None, None);
        assert_eq!(
            check_stake_valid_delegation(&delegated_stake_account, &vote_account),
            Ok(Delegation {
                voter_pubkey: vote_account,
                ..Delegation::default()
            })
        );

        // wrong delegation
        let delegated_stake_account = get_delegated_stake_account(None, None, None);
        assert_eq!(
            check_stake_valid_delegation(&delegated_stake_account, &vote_account),
            Err(ErrorCode::BondStakeWrongDelegation.into())
        );
    }

    #[test]
    pub fn stake_initialized_with_authority_check() {
        let uninitialized_stake_account = get_stake_account(StakeStateV2::Uninitialized);
        assert_eq!(
            check_stake_is_initialized_with_withdrawer_authority(
                &uninitialized_stake_account,
                &Pubkey::default(),
                ""
            ),
            Err(ErrorCode::UninitializedStake.into())
        );
        let rewards_pool_stake_account = get_stake_account(StakeStateV2::RewardsPool);
        assert_eq!(
            check_stake_is_initialized_with_withdrawer_authority(
                &rewards_pool_stake_account,
                &Pubkey::default(),
                ""
            ),
            Err(ErrorCode::UninitializedStake.into())
        );

        let initialized_stake_account =
            get_stake_account(StakeStateV2::Initialized(Meta::default()));
        assert_eq!(
            check_stake_is_initialized_with_withdrawer_authority(
                &initialized_stake_account,
                &Pubkey::default(),
                ""
            ),
            Ok(Meta::default())
        );
        let default_delegated_stake_account = get_stake_account(StakeStateV2::Stake(
            Meta::default(),
            Stake::default(),
            StakeFlags::empty(),
        ));
        assert_eq!(
            check_stake_is_initialized_with_withdrawer_authority(
                &default_delegated_stake_account,
                &Pubkey::default(),
                ""
            ),
            Ok(Meta::default())
        );

        // correct owner
        let withdrawer = Pubkey::new_unique();
        let staker = Pubkey::new_unique();
        let delegated_stake_account =
            get_delegated_stake_account(None, Some(withdrawer), Some(staker));
        assert_eq!(
            check_stake_is_initialized_with_withdrawer_authority(
                &delegated_stake_account,
                &withdrawer,
                ""
            ),
            Ok(Meta {
                authorized: Authorized { withdrawer, staker },
                ..Meta::default()
            })
        );

        // wrong owner
        let wrong_withdrawer = Pubkey::new_unique();
        let delegated_stake_account =
            get_delegated_stake_account(None, Some(withdrawer), Some(staker));
        assert_eq!(
            check_stake_is_initialized_with_withdrawer_authority(
                &delegated_stake_account,
                &wrong_withdrawer,
                ""
            ),
            Err(ErrorCode::WrongStakeAccountWithdrawer.into())
        );
    }

    #[test]
    pub fn stake_is_not_locked_check() {
        let clock = get_clock();

        // no lock on default stake account
        let unlocked_stake_account = get_stake_account(StakeStateV2::Uninitialized);
        assert_eq!(
            check_stake_is_not_locked(&unlocked_stake_account, &clock, ""),
            Ok(())
        );
        let rewards_pool_stake_account = get_stake_account(StakeStateV2::RewardsPool);
        assert_eq!(
            check_stake_is_not_locked(&rewards_pool_stake_account, &clock, ""),
            Ok(())
        );

        let initialized_stake_account =
            get_stake_account(StakeStateV2::Initialized(Meta::default()));
        assert_eq!(
            check_stake_is_not_locked(&initialized_stake_account, &clock, ""),
            Ok(())
        );
        let default_delegated_stake_account = get_stake_account(StakeStateV2::Stake(
            Meta::default(),
            Stake::default(),
            StakeFlags::empty(),
        ));
        assert_eq!(
            check_stake_is_not_locked(&default_delegated_stake_account, &clock, ""),
            Ok(())
        );

        let custodian = Pubkey::new_unique();
        let epoch_lockup = Lockup {
            epoch: clock.epoch + 1, // lock-up to the next epoch
            unix_timestamp: 0,
            custodian,
        };
        let epoch_locked_stake_account = get_stake_account(StakeStateV2::Stake(
            Meta {
                lockup: epoch_lockup,
                ..Meta::default()
            },
            Stake::default(),
            StakeFlags::empty(),
        ));

        assert!(clock.epoch > 0 && clock.unix_timestamp > 0);

        // locked
        assert_eq!(
            check_stake_is_not_locked(&epoch_locked_stake_account, &clock, ""),
            Err(ErrorCode::StakeLockedUp.into())
        );
        assert_eq!(
            check_stake_is_not_locked(&epoch_locked_stake_account, &clock, ""),
            Err(ErrorCode::StakeLockedUp.into())
        );

        let unix_timestamp_lockup = Lockup {
            epoch: 0,
            unix_timestamp: clock.unix_timestamp + 1, // lock-up to the future timestamp
            custodian,
        };
        let unix_locked_stake_account = get_stake_account(StakeStateV2::Stake(
            Meta {
                lockup: unix_timestamp_lockup,
                ..Meta::default()
            },
            Stake::default(),
            StakeFlags::empty(),
        ));
        assert_eq!(
            check_stake_is_not_locked(&unix_locked_stake_account, &clock, ""),
            Err(ErrorCode::StakeLockedUp.into())
        );
    }

    #[test]
    pub fn stake_is_activated_or_activating_check() {
        let clock = get_clock();
        let stake_history = StakeHistory::default();

        // no stake delegation
        let no_stake_stake_account = get_stake_account(StakeStateV2::Uninitialized);
        assert_eq!(
            check_stake_exist_and_activating_or_activated(
                &no_stake_stake_account,
                clock.epoch,
                &stake_history
            ),
            Err(ErrorCode::StakeNotDelegated.into())
        );
        let rewards_pool_stake_account = get_stake_account(StakeStateV2::RewardsPool);
        assert_eq!(
            check_stake_exist_and_activating_or_activated(
                &rewards_pool_stake_account,
                clock.epoch,
                &stake_history
            ),
            Err(ErrorCode::StakeNotDelegated.into())
        );
        let initialized_stake_account =
            get_stake_account(StakeStateV2::Initialized(Meta::default()));
        assert_eq!(
            check_stake_exist_and_activating_or_activated(
                &initialized_stake_account,
                clock.epoch,
                &stake_history
            ),
            Err(ErrorCode::StakeNotDelegated.into())
        );

        // delegated but no stake
        let delegated_stake_state =
            StakeStateV2::Stake(Meta::default(), Stake::default(), StakeFlags::empty());
        let delegated_stake_account = get_stake_account(delegated_stake_state);
        assert_eq!(
            get_delegation_state(&delegated_stake_account, clock.epoch, &stake_history),
            DelegationState::Deactivated
        );
        assert_eq!(
            check_stake_exist_and_activating_or_activated(
                &delegated_stake_account,
                clock.epoch,
                &stake_history
            ),
            Err(ErrorCode::NoStakeOrNotActivatingOrActivated.into())
        );

        // requirements for the mocked clock instance
        assert!(clock.epoch > 0);

        let stake_state_deactivated = StakeStateV2::Stake(
            Meta::default(),
            Stake {
                delegation: Delegation {
                    stake: 100,
                    activation_epoch: u64::MAX,
                    deactivation_epoch: clock.epoch - 1,
                    ..Delegation::default()
                },
                ..Stake::default()
            },
            StakeFlags::empty(),
        );
        let stake_account_deactivated = get_stake_account(stake_state_deactivated);
        assert_eq!(
            get_delegation_state(&stake_account_deactivated, clock.epoch, &stake_history),
            DelegationState::Deactivated
        );
        assert_eq!(
            check_stake_exist_and_activating_or_activated(
                &stake_account_deactivated,
                clock.epoch,
                &stake_history
            ),
            Err(ErrorCode::NoStakeOrNotActivatingOrActivated.into())
        );

        let stake_state_deactivated_2 = StakeStateV2::Stake(
            Meta::default(),
            Stake {
                delegation: Delegation {
                    stake: 100,
                    activation_epoch: clock.epoch,
                    deactivation_epoch: clock.epoch,
                    ..Delegation::default()
                },
                ..Stake::default()
            },
            StakeFlags::empty(),
        );
        let stake_account_deactivated_2 = get_stake_account(stake_state_deactivated_2);
        assert_eq!(
            get_delegation_state(&stake_account_deactivated_2, clock.epoch, &stake_history),
            DelegationState::Deactivated
        );
        assert_eq!(
            check_stake_exist_and_activating_or_activated(
                &stake_account_deactivated_2,
                clock.epoch,
                &stake_history
            ),
            Err(ErrorCode::NoStakeOrNotActivatingOrActivated.into())
        );

        let stake_state_deactivating = StakeStateV2::Stake(
            Meta::default(),
            Stake {
                delegation: Delegation {
                    stake: 100,
                    activation_epoch: u64::MAX,
                    deactivation_epoch: clock.epoch,
                    ..Delegation::default()
                },
                ..Stake::default()
            },
            StakeFlags::empty(),
        );
        let stake_account_deactivating = get_stake_account(stake_state_deactivating);
        assert_eq!(
            get_delegation_state(&stake_account_deactivating, clock.epoch, &stake_history),
            DelegationState::Deactivating
        );
        assert_eq!(
            check_stake_exist_and_activating_or_activated(
                &stake_account_deactivating,
                clock.epoch,
                &stake_history
            ),
            Err(ErrorCode::NoStakeOrNotActivatingOrActivated.into())
        );

        let stake_activating = Stake {
            delegation: Delegation {
                stake: 100,
                activation_epoch: clock.epoch,
                ..Delegation::default()
            },
            ..Stake::default()
        };
        let stake_state_activating =
            StakeStateV2::Stake(Meta::default(), stake_activating, StakeFlags::empty());
        let stake_account_activating = get_stake_account(stake_state_activating);
        assert_eq!(
            get_delegation_state(&stake_account_activating, clock.epoch, &stake_history),
            DelegationState::Activating
        );
        assert_eq!(
            check_stake_exist_and_activating_or_activated(
                &stake_account_activating,
                clock.epoch,
                &stake_history
            ),
            Ok(stake_activating)
        );

        let stake_activated = Stake {
            delegation: Delegation {
                stake: 100,
                activation_epoch: clock.epoch - 1,
                ..Delegation::default()
            },
            ..Stake::default()
        };
        let stake_state_activated =
            StakeStateV2::Stake(Meta::default(), stake_activated, StakeFlags::empty());
        let stake_account_activated = get_stake_account(stake_state_activated);
        assert_eq!(
            get_delegation_state(&stake_account_activated, clock.epoch, &stake_history),
            DelegationState::Activated
        );
        assert_eq!(
            check_stake_exist_and_activating_or_activated(
                &stake_account_activated,
                clock.epoch,
                &stake_history
            ),
            Ok(stake_activated)
        );
    }

    #[derive(PartialEq, Debug)]
    enum DelegationState {
        Activating,
        Deactivating,
        Activated,
        Deactivated,
        Fresh,
    }

    fn get_delegation_state(
        stake_account: &StakeAccount,
        epoch: Epoch,
        stake_history: &StakeHistory,
    ) -> DelegationState {
        match stake_account.stake() {
            None => DelegationState::Fresh,
            Some(stake) => {
                let StakeHistoryEntry {
                    effective,
                    activating,
                    deactivating,
                } = stake
                    .delegation
                    .stake_activating_and_deactivating(epoch, stake_history, None);

                println!(
                    "get_delegation_state: [effective:{effective}/activating:{activating}/deactivating:{deactivating}]"
                );
                if activating > 0 {
                    DelegationState::Activating
                } else if deactivating > 0 {
                    DelegationState::Deactivating
                } else if effective > 0 {
                    DelegationState::Activated
                } else {
                    DelegationState::Deactivated
                }
            }
        }
    }

    pub fn get_stake_account(stake_state: StakeStateV2) -> StakeAccount {
        let stake_state_vec = borsh::to_vec(&stake_state).unwrap();
        let mut stake_state_data = stake_state_vec.as_slice();
        StakeAccount::try_deserialize(&mut stake_state_data).unwrap()
    }

    pub fn get_delegated_stake_account(
        voter_pubkey: Option<Pubkey>,
        withdrawer: Option<Pubkey>,
        staker: Option<Pubkey>,
    ) -> StakeAccount {
        let delegation = Delegation {
            voter_pubkey: voter_pubkey.unwrap_or(Pubkey::new_unique()),
            ..Delegation::default()
        };
        let stake = Stake {
            delegation,
            ..Stake::default()
        };
        let meta = Meta {
            authorized: Authorized {
                withdrawer: withdrawer.unwrap_or(Pubkey::new_unique()),
                staker: staker.unwrap_or(Pubkey::new_unique()),
            },
            ..Meta::default()
        };
        get_stake_account(StakeStateV2::Stake(meta, stake, StakeFlags::empty()))
    }

    pub fn get_clock() -> Clock {
        Clock {
            slot: 1,
            epoch_start_timestamp: 2,
            epoch: 3,
            leader_schedule_epoch: 4,
            unix_timestamp: 5,
        }
    }

    pub fn get_vote_account_data() -> (VoteInit, Vec<u8>) {
        let clock = get_clock();
        let vote_init = VoteInit {
            node_pubkey: Pubkey::new_unique(),
            authorized_voter: Pubkey::new_unique(),
            authorized_withdrawer: Pubkey::new_unique(),
            commission: 0,
        };
        let vote_state = VoteStateV3::new(&vote_init, &clock);
        let vote_state_versions = VoteStateVersions::V3(Box::new(vote_state));
        let serialized_data = bincode::serialize(&vote_state_versions).unwrap();
        (vote_init, serialized_data)
    }

    /// Real V4 (SIMD-0185) vote account data captured from mainnet
    /// (Chorus6Kis8tFHA7AowrPMcRJk3LbApHTYpgSNXzY5KE)
    /// Vote state type discriminant: 3
    pub fn get_vote_account_v4_data() -> (Pubkey, Pubkey, Vec<u8>) {
        let serialized_data = include_bytes!("fixtures/chorus_v4_vote_account.bin").to_vec();

        let node_pubkey = pubkey!("ChorusmmK7i1AxXeiTtQgQZhQNiXYU84ULeaYF1EH15n");
        let authorized_withdrawer = pubkey!("JCkod8xUb83ejQ9pLq9tTDrpEQAuiWrcLWX6AS5gp2mp");

        // sanity: discriminant is 3 (V4)
        assert_eq!(
            u32::from_le_bytes(serialized_data[0..4].try_into().unwrap()),
            3
        );
        // sanity: expected size
        assert_eq!(serialized_data.len(), 3762);

        (node_pubkey, authorized_withdrawer, serialized_data)
    }

    #[test]
    pub fn vote_account_v4_identity_and_withdrawer_check() {
        let (node_pubkey, authorized_withdrawer, mut serialized_data) = get_vote_account_v4_data();
        let mut lamports = 387_379_824_515_u64;
        let account_key = Pubkey::new_unique();
        let owner = vote_program_id();
        let account = AccountInfo::new(
            &account_key,
            false,
            true,
            &mut lamports,
            serialized_data.deref_mut(),
            &owner,
            false,
        );
        let unchecked_account = UncheckedAccount::try_from(&account);

        // validator identity is correctly parsed from V4
        check_vote_account_validator_identity(&unchecked_account, &node_pubkey).unwrap();
        // wrong identity is rejected
        assert_eq!(
            check_vote_account_validator_identity(&unchecked_account, &Pubkey::default()),
            Err(ErrorCode::VoteAccountValidatorIdentityMismatch.into())
        );

        // authorized withdrawer is correctly parsed from V4
        let parsed_withdrawer =
            get_validator_vote_account_authorized_withdrawer(&unchecked_account).unwrap();
        assert_eq!(parsed_withdrawer, authorized_withdrawer);
    }

    #[test]
    pub fn vote_account_v4_bond_authority_check() {
        let (node_pubkey, _, mut serialized_data) = get_vote_account_v4_data();
        let mut lamports = 387_379_824_515_u64;
        let account_key = Pubkey::new_unique();
        let owner = vote_program_id();
        let account = AccountInfo::new(
            &account_key,
            false,
            true,
            &mut lamports,
            serialized_data.deref_mut(),
            &owner,
            false,
        );
        let unchecked_account = UncheckedAccount::try_from(&account);

        let bond_authority = Pubkey::new_unique();
        // bond authority itself is accepted
        assert!(check_bond_authority(
            &bond_authority,
            &test_bond_with_authority(bond_authority),
            &unchecked_account,
        ));
        // validator identity (node_pubkey) from V4 is accepted as authority
        assert!(check_bond_authority(
            &node_pubkey,
            &test_bond_with_authority(bond_authority),
            &unchecked_account,
        ));
        // random key is rejected
        assert!(!check_bond_authority(
            &Pubkey::new_unique(),
            &test_bond_with_authority(bond_authority),
            &unchecked_account,
        ));
    }
}

#[cfg(test)]
mod proptests {
    use super::*;
    use crate::utils::{
        STAKE_LIST_DISCRIMINATOR, STAKE_LIST_HEADER_LEN, STATE_MIN_LEN,
        STATE_STAKE_LIST_ACCOUNT_OFFSET, STATE_STAKE_LIST_COUNT_OFFSET,
        STATE_STAKE_LIST_ITEM_SIZE_OFFSET,
    };
    use proptest::collection::vec;
    use proptest::prelude::*;
    use solana_stake_interface::stake_flags::StakeFlags;
    use solana_stake_interface::stake_history::StakeHistory;
    use solana_stake_interface::state::{Authorized, Lockup};

    fn stake_account(state: StakeStateV2) -> StakeAccount {
        let bytes = borsh::to_vec(&state).unwrap();
        StakeAccount::try_deserialize(&mut bytes.as_slice()).unwrap()
    }

    fn clock(epoch: u64, unix_timestamp: i64) -> Clock {
        Clock {
            epoch,
            unix_timestamp,
            ..Clock::default()
        }
    }

    /// Vote account data from the 4-byte type header on (real vote accounts always carry it):
    /// arbitrary bytes, or a known type header followed by field bytes around the 36/68 boundaries.
    fn vote_account_data() -> impl Strategy<Value = Vec<u8>> {
        prop_oneof![
            vec(any::<u8>(), 4..100),
            (0u32..=3, vec(any::<u8>(), 0..80)).prop_map(|(version, fields)| {
                let mut data = version.to_le_bytes().to_vec();
                data.extend(fields);
                data
            }),
        ]
    }

    proptest! {
        #[test]
        fn vote_account_fields_match_offsets(
            data in vote_account_data(),
            owner_is_vote in any::<bool>(),
        ) {
            let key = Pubkey::new_unique();
            let owner = if owner_is_vote { vote_program_id() } else { Pubkey::new_unique() };
            let mut lamports = 1u64;
            let mut data = data;
            let expected = data.clone();
            let info = AccountInfo::new(&key, false, false, &mut lamports, &mut data, &owner, false);
            let acc = UncheckedAccount::try_from(&info);
            let identity = get_validator_vote_account_validator_identity(&acc);
            let withdrawer = get_validator_vote_account_authorized_withdrawer(&acc);
            let known_type = expected.len() >= 4
                && u32::from_le_bytes(expected[..4].try_into().unwrap()) <= 3;
            if owner_is_vote && known_type && expected.len() >= 36 {
                prop_assert_eq!(identity.unwrap().to_bytes(), <[u8; 32]>::try_from(&expected[4..36]).unwrap());
            } else {
                prop_assert!(identity.is_err());
            }
            if owner_is_vote && known_type && expected.len() >= 68 {
                prop_assert_eq!(withdrawer.unwrap().to_bytes(), <[u8; 32]>::try_from(&expected[36..68]).unwrap());
            } else {
                prop_assert!(withdrawer.is_err());
            }
        }

        #[test]
        fn lockup_blocks_exactly_when_in_force(
            epoch in any::<u64>(),
            ts in any::<i64>(),
            lock_epoch in any::<u64>(),
            lock_ts in any::<i64>(),
        ) {
            let lockup = Lockup { unix_timestamp: lock_ts, epoch: lock_epoch, custodian: Pubkey::new_unique() };
            let acc = stake_account(StakeStateV2::Initialized(Meta { lockup, ..Meta::default() }));
            let res = check_stake_is_not_locked(&acc, &clock(epoch, ts), "stake");
            let locked = lock_ts > ts || lock_epoch > epoch;
            prop_assert_eq!(res.is_err(), locked);
        }

        #[test]
        fn withdrawer_check_matches_equality(w in any::<[u8; 32]>(), a in any::<[u8; 32]>()) {
            let meta = Meta { authorized: Authorized { staker: Pubkey::default(), withdrawer: Pubkey::new_from_array(w) }, ..Meta::default() };
            let acc = stake_account(StakeStateV2::Initialized(meta));
            let res = check_stake_is_initialized_with_withdrawer_authority(&acc, &Pubkey::new_from_array(a), "s");
            prop_assert_eq!(res.is_ok(), w == a);
        }

        #[test]
        fn activation_check_without_history(
            stake in any::<u64>(),
            activation in any::<u64>(),
            deactivation in any::<u64>(),
            epoch in any::<u64>(),
        ) {
            let delegation = Delegation {
                voter_pubkey: Pubkey::default(),
                stake,
                activation_epoch: activation,
                deactivation_epoch: deactivation,
                ..Delegation::default()
            };
            let st = Stake { delegation, ..Stake::default() };
            let acc = stake_account(StakeStateV2::Stake(Meta::default(), st, StakeFlags::empty()));
            let res = check_stake_exist_and_activating_or_activated(&acc, epoch, &StakeHistory::default());
            if stake == 0 {
                prop_assert!(res.is_err());
            }
            // fully active or still warming up, never deactivated
            if stake > 0 && activation <= epoch && deactivation == u64::MAX {
                prop_assert!(res.is_ok());
            }
            // cooled down completely
            if stake > 0 && activation < deactivation && deactivation < epoch {
                prop_assert!(res.is_err());
            }
        }

        #[test]
        fn marinade_member_check(
            records in vec(any::<[u8; 32]>(), 0..8),
            live_raw in 0usize..9,
            item_size in 32usize..70,
            probe_idx in any::<prop::sample::Index>(),
            probe_is_member in any::<bool>(),
            foreign in any::<[u8; 32]>(),
            bad_state_owner in any::<bool>(),
            bad_list_owner in any::<bool>(),
            bad_list_key in any::<bool>(),
        ) {
            let live = live_raw.min(records.len());
            let mut list = vec![0u8; STAKE_LIST_HEADER_LEN + records.len() * item_size];
            list[..8].copy_from_slice(&STAKE_LIST_DISCRIMINATOR);
            for (i, r) in records.iter().enumerate() {
                let o = STAKE_LIST_HEADER_LEN + i * item_size;
                list[o..o + 32].copy_from_slice(r);
            }
            let list_key = Pubkey::new_unique();
            let mut state = vec![0u8; STATE_MIN_LEN];
            let announced_key = if bad_list_key { Pubkey::new_unique() } else { list_key };
            state[STATE_STAKE_LIST_ACCOUNT_OFFSET..STATE_STAKE_LIST_ITEM_SIZE_OFFSET].copy_from_slice(announced_key.as_ref());
            state[STATE_STAKE_LIST_ITEM_SIZE_OFFSET..STATE_STAKE_LIST_COUNT_OFFSET].copy_from_slice(&(item_size as u32).to_le_bytes());
            state[STATE_STAKE_LIST_COUNT_OFFSET..STATE_MIN_LEN].copy_from_slice(&(live as u32).to_le_bytes());

            let probe = if probe_is_member && !records.is_empty() {
                records[probe_idx.index(records.len())]
            } else {
                foreign
            };
            let is_live_member = records[..live].contains(&probe);

            let state_key = MARINADE_LIQUID_STATE;
            let state_owner = if bad_state_owner { Pubkey::new_unique() } else { MARINADE_LIQUID_PROGRAM_ID };
            let list_owner = if bad_list_owner { Pubkey::new_unique() } else { MARINADE_LIQUID_PROGRAM_ID };
            let (mut l1, mut l2) = (1u64, 1u64);
            let state_info = AccountInfo::new(&state_key, false, false, &mut l1, &mut state, &state_owner, false);
            let list_info = AccountInfo::new(&list_key, false, false, &mut l2, &mut list, &list_owner, false);
            let state_acc = UncheckedAccount::try_from(&state_info);
            let list_acc = UncheckedAccount::try_from(&list_info);

            let res = check_marinade_liquid_stake_list_member(
                Some(&state_acc), Some(&list_acc), &Pubkey::new_from_array(probe));
            prop_assert_eq!(
                res.is_ok(),
                is_live_member && !bad_state_owner && !bad_list_owner && !bad_list_key
            );
            // a missing optional account is always an error
            prop_assert!(check_marinade_liquid_stake_list_member(None, Some(&list_acc), &Pubkey::new_from_array(probe)).is_err());
            prop_assert!(check_marinade_liquid_stake_list_member(Some(&state_acc), None, &Pubkey::new_from_array(probe)).is_err());
        }
    }
}
