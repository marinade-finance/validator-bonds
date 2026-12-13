use anchor_client::{DynSigner, Program};
use anyhow::anyhow;
use log::warn;
use solana_client::nonblocking::rpc_client::RpcClient;
use solana_sdk::clock::Clock;
use solana_sdk::pubkey::Pubkey;
use solana_sdk::sysvar::clock::ID as clock_sysvar_id;
use solana_sdk_ids::sysvar::stake_history::ID as stake_history_sysvar_id;
use solana_stake_interface::program::ID as stake_program_id;
use solana_stake_interface::stake_history::StakeHistoryEntry;
use solana_stake_interface::state::StakeStateV2;
use solana_transaction_builder::{group, Group};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::str::FromStr;
use std::sync::Arc;
use validator_bonds::instructions::MergeStakeArgs;
use validator_bonds::ID as validator_bonds_id;
use validator_bonds_common::constants::find_event_authority;
use validator_bonds_common::stake_accounts::{
    is_locked, settlement_source, CollectedStakeAccount, CollectedStakeAccounts, StakeActivation,
};

// The bonds program checks the stored Meta.rent_exempt_reserve, which the stake program still pins at this value (SIMD-0490) even though live rent is now lower (SIMD-0437); for live rent use fetch_stake_account_rent.
pub const STAKE_ACCOUNT_PSEUDO_RENT_EXEMPT_RESERVE: u64 = 2282880;

// Live rent for a stake account, i.e. what Anchor's `init` pays for a `split_stake_account`.
pub async fn fetch_stake_account_rent(rpc_client: Arc<RpcClient>) -> anyhow::Result<u64> {
    rpc_client
        .get_minimum_balance_for_rent_exemption(std::mem::size_of::<StakeStateV2>())
        .await
        .map_err(|e| anyhow!("Cannot fetch stake account rent exemption: {e:?}"))
}

pub const MARINADE_LIQUID_STAKER_AUTHORITY: &str = "4bZ6o3eUUNXhKuqjdCnCoPAoLgWiuLYixKaxoa8PpiKk";
pub const MARINADE_INSTITUTIONAL_STAKER_AUTHORITY: &str =
    "STNi1NHDUi6Hvibvonawgze8fM83PFLeJhuGMEXyGps";

// Stake accounts that were not closed by pipeline for some prevalent reasons
pub const IGNORE_DANGLING_NOT_CLOSABLE_STAKE_ACCOUNTS_LIST: [&str; 2] = [
    // [GEN-5105]: stake accounts belonging to validator accounts that were closed before stake account could be reset (the Settlement was closed)
    // these are for vote account: 84gebYpPpEafPeGJUVA8QzfaTQC3GeyVufCTHpqsQqE2, bond account: Agw2pSmo64BSduy7Q9Ua7ABYzLXGz4zxsqM9u1YMxWS3
    "5u7Dk8JqVJ5CFmxtXEfZJ53wELX4tibwVur9k5k2KGPJ",
    "HZa2FDjWXepz58NwnuDxNp3T7FXCDNKt7YzpPBBpPdtj",
];

// Prioritize collected stake accounts where to claim to.
// - error if all are locked or no stake accounts
pub fn prioritize_for_claiming(
    stake_accounts: &CollectedStakeAccounts,
    stake_activation: &StakeActivation,
) -> anyhow::Result<Pubkey> {
    let mut non_locked_stake_accounts = stake_accounts
        .iter()
        .filter(|(_, _, stake)| !is_locked(stake, &stake_activation.clock))
        .collect::<Vec<_>>();
    non_locked_stake_accounts.sort_by_cached_key(|(_, lamports, stake_account)| {
        get_claiming_priority_key(stake_account, *lamports, stake_activation)
    });
    if let Some((pubkey, _, _)) = non_locked_stake_accounts.first() {
        Ok(*pubkey)
    } else if !stake_accounts.is_empty() {
        // NO non-locked stake accounts but(!) some exists, i.e., all available locked
        Err(anyhow!(
            "All stake accounts are locked for claiming ({})",
            stake_accounts.len()
        ))
    } else {
        Err(anyhow!("No stake accounts for claiming"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StakeAccountStateType {
    DelegatedAndDeactivating,
    DelegatedAndActivating,
    DelegatedAndDeactivated,
    DelegatedAndActive,
    Initialized,
    NonAuthorized,
}

pub fn get_stake_state_type(
    stake_account_state: &StakeStateV2,
    stake_activation: &StakeActivation,
) -> StakeAccountStateType {
    if let StakeStateV2::Initialized(_) = stake_account_state {
        // stake account is initialized and not delegated, it can be delegated just now
        StakeAccountStateType::Initialized
    } else if let Some(delegation) = stake_account_state.delegation() {
        // stake account was delegated, verification of the delegation state
        let StakeHistoryEntry {
            effective,
            deactivating,
            activating,
        } = stake_activation.status(&delegation);
        if effective == 0 && activating == 0 {
            // all available for immediate delegation
            StakeAccountStateType::DelegatedAndDeactivated
        } else if deactivating > 0 {
            // stake is deactivating, possible to delegate in the next epoch
            StakeAccountStateType::DelegatedAndDeactivating
        } else if activating > 0 {
            // activating thus not possible to delegate soon (first need to un-delegate and then delegate)
            StakeAccountStateType::DelegatedAndActivating
        } else {
            // delegated and active, we need to deactivate and wait for next epoch to delegate
            StakeAccountStateType::DelegatedAndActive
        }
    } else {
        StakeAccountStateType::NonAuthorized
    }
}

pub fn get_delegated_amount(
    stake_account_state: &StakeStateV2,
    stake_activation: &StakeActivation,
) -> u64 {
    if let Some(delegation) = stake_account_state.delegation() {
        let StakeHistoryEntry {
            effective,
            deactivating: _,
            activating,
        } = stake_activation.status(&delegation);
        // Not an addend: Agave's `with_deactivating` sets `effective` to that same amount.
        effective + activating
    } else {
        0
    }
}

/// Ordering key for define priority of stake accounts for claiming
#[derive(Debug, Clone, Copy)]
struct ClaimingPriorityKey {
    priority: u8,
    second_priority: u64,
}

impl ClaimingPriorityKey {
    fn simple(priority: u8) -> Self {
        Self {
            priority,
            second_priority: 0,
        }
    }

    fn full(priority: u8, second_priority: u64) -> Self {
        Self {
            priority,
            second_priority,
        }
    }
}

impl PartialEq for ClaimingPriorityKey {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority && self.second_priority == other.second_priority
    }
}
impl Eq for ClaimingPriorityKey {}

impl PartialOrd for ClaimingPriorityKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ClaimingPriorityKey {
    fn cmp(&self, other: &Self) -> Ordering {
        match self.priority.cmp(&other.priority) {
            Ordering::Equal => self.second_priority.cmp(&other.second_priority),
            ordering => ordering,
        }
    }
}

fn get_claiming_priority_key(
    stake_account: &StakeStateV2,
    lamports: u64,
    stake_activation: &StakeActivation,
) -> ClaimingPriorityKey {
    let staker = if let Some(authorized) = stake_account.authorized() {
        authorized.staker
    } else {
        Pubkey::default()
    };
    // Marinade liquid and institutional stake accounts need a different priority to other types
    if staker == Pubkey::from_str(MARINADE_LIQUID_STAKER_AUTHORITY).unwrap() {
        match get_stake_state_type(stake_account, stake_activation) {
            StakeAccountStateType::DelegatedAndActive => ClaimingPriorityKey::simple(0),
            StakeAccountStateType::DelegatedAndActivating => ClaimingPriorityKey::simple(1),
            StakeAccountStateType::DelegatedAndDeactivating => ClaimingPriorityKey::simple(2),
            StakeAccountStateType::Initialized => ClaimingPriorityKey::simple(3),
            StakeAccountStateType::DelegatedAndDeactivated => ClaimingPriorityKey::simple(4),
            StakeAccountStateType::NonAuthorized => ClaimingPriorityKey::simple(255),
        }
    } else if staker == Pubkey::from_str(MARINADE_INSTITUTIONAL_STAKER_AUTHORITY).unwrap() {
        match get_stake_state_type(stake_account, stake_activation) {
            StakeAccountStateType::DelegatedAndDeactivated => {
                ClaimingPriorityKey::full(0, lamports)
            }
            StakeAccountStateType::Initialized => ClaimingPriorityKey::full(1, lamports),
            StakeAccountStateType::DelegatedAndDeactivating => {
                ClaimingPriorityKey::full(2, lamports)
            }
            StakeAccountStateType::DelegatedAndActive => ClaimingPriorityKey::full(3, lamports),
            StakeAccountStateType::DelegatedAndActivating => ClaimingPriorityKey::full(4, lamports),
            StakeAccountStateType::NonAuthorized => ClaimingPriorityKey::full(255, lamports),
        }
    } else {
        match get_stake_state_type(stake_account, stake_activation) {
            StakeAccountStateType::Initialized => ClaimingPriorityKey::simple(0),
            StakeAccountStateType::DelegatedAndDeactivated => ClaimingPriorityKey::simple(1),
            StakeAccountStateType::DelegatedAndDeactivating => ClaimingPriorityKey::simple(2),
            StakeAccountStateType::DelegatedAndActive => ClaimingPriorityKey::simple(3),
            StakeAccountStateType::DelegatedAndActivating => ClaimingPriorityKey::simple(4),
            StakeAccountStateType::NonAuthorized => ClaimingPriorityKey::simple(255),
        }
    }
}

pub fn filter_settlement_funded(
    stake_accounts: CollectedStakeAccounts,
    clock: &Clock,
) -> CollectedStakeAccounts {
    stake_accounts
        .into_iter()
        .filter(|(_, _, state)| {
            let is_settlement_funded = if let Some(authorized) = state.authorized() {
                authorized.staker != authorized.withdrawer
            } else {
                false
            };
            is_settlement_funded && !is_locked(state, clock)
        })
        .collect()
}

/// Sum of lamports held by the stake accounts funding a Settlement — those whose staker authority
/// is `settlement_staker_authority` and that can pay its claims now (`settlement_source`:
/// initialized, or deactivated and delegated to `vote_account`, and not locked) — with each
/// account's retained `minimal_stake_lamports` buffer excluded so the result reflects the
/// claim-covering amount. An account that cannot pay claims (e.g. active stake) does not count as
/// funding.
///
/// Used because Marinade-funded settlements are funded by creating such a stake account directly
/// (initialized, not delegated) instead of via the `fund_settlement` instruction, so their
/// `Settlement.lamports_funded` stays `0` and the stake accounts are the only on-chain record of
/// how much was funded.
pub fn settlement_funded_claimable_lamports(
    settlement_staker_authority: &Pubkey,
    vote_account: &Pubkey,
    stake_accounts: &CollectedStakeAccounts,
    minimal_stake_lamports: u64,
    stake_activation: &StakeActivation,
) -> u64 {
    stake_accounts
        .iter()
        .filter(|(_, _, state)| {
            matches!(state.authorized(), Some(authorized) if authorized.staker == *settlement_staker_authority)
                && settlement_source(state, vote_account, stake_activation).is_some()
        })
        .map(|(_, lamports, _)| lamports.saturating_sub(minimal_stake_lamports))
        .sum()
}

/// Plans merges of `stake_accounts`: per stake state the account holding the most lamports is the
/// destination and the other accounts of that state are its sources, as `merge_stake` requires the
/// destination to hold at least as many lamports as the source. States with a single account are
/// left out. Groups keep the order of their first account; equal lamports keep the first account.
pub fn plan_merges_into_largest<'a>(
    stake_accounts: &'a [CollectedStakeAccount],
    stake_activation: &StakeActivation,
) -> Vec<(
    &'a CollectedStakeAccount,
    StakeAccountStateType,
    Vec<&'a CollectedStakeAccount>,
)> {
    let mut by_state: Vec<(StakeAccountStateType, Vec<&'a CollectedStakeAccount>)> = vec![];
    for stake_account in stake_accounts {
        let state_type = get_stake_state_type(&stake_account.2, stake_activation);
        match by_state.iter_mut().find(|(s, _)| *s == state_type) {
            Some((_, accounts)) => accounts.push(stake_account),
            None => by_state.push((state_type, vec![stake_account])),
        }
    }
    by_state
        .into_iter()
        .filter(|(_, accounts)| accounts.len() > 1)
        .map(|(state_type, accounts)| {
            let destination = accounts
                .iter()
                .copied()
                .reduce(|largest, a| if a.1 > largest.1 { a } else { largest })
                .expect("state group is not empty");
            let sources = accounts
                .into_iter()
                .filter(|a| a.0 != destination.0)
                .collect();
            (destination, state_type, sources)
        })
        .collect()
}

/// One merge group per source into `destination_stake`, and the sources that cannot merge:
/// those of another state and those holding more lamports than `destination_lamports`
/// (`merge_stake` requires the destination to hold at least as many lamports as the source).
#[allow(clippy::too_many_arguments)]
pub async fn prepare_merge_instructions(
    stake_accounts_to_merge: Vec<&CollectedStakeAccount>,
    destination_stake: Pubkey,
    destination_lamports: u64,
    destination_stake_state_type: StakeAccountStateType,
    settlement_address: &Pubkey,
    vote_account_address: Option<&Pubkey>,
    program: &Program<Arc<DynSigner>>,
    config_address: &Pubkey,
    staker_authority: &Pubkey,
    stake_activation: &StakeActivation,
) -> anyhow::Result<(Vec<Group>, Vec<Pubkey>)> {
    let mut groups: Vec<Group> = vec![];
    let mut non_mergeable_stake_accounts: Vec<Pubkey> = vec![];
    // one source merged twice fails the whole transaction it is batched in
    let mut seen: HashSet<Pubkey> = HashSet::new();
    // can we merge stake accounts? (stake accounts can be merged only when both in the same state)
    for (stake_account_address, stake_account_lamports, stake_account_state) in
        stake_accounts_to_merge
    {
        if *stake_account_address == destination_stake || !seen.insert(*stake_account_address) {
            continue;
        }
        let stake_account_to_merge_state_type =
            get_stake_state_type(stake_account_state, stake_activation);
        if stake_account_to_merge_state_type != destination_stake_state_type {
            // will be funded each separately
            warn!(
                "Cannot merge stake accounts {} and {} for funding settlement {} (vote account {}) as they are in different states",
                stake_account_address,
                destination_stake,
                settlement_address,
                vote_account_address.map_or_else(|| "not-known".to_string(), |v| v.to_string())
            );
            non_mergeable_stake_accounts.push(*stake_account_address);
        } else if *stake_account_lamports > destination_lamports {
            warn!(
                "Cannot merge stake account {} ({} lamports) into smaller {} ({} lamports) for settlement {} (vote account {})",
                stake_account_address,
                stake_account_lamports,
                destination_stake,
                destination_lamports,
                settlement_address,
                vote_account_address.map_or_else(|| "not-known".to_string(), |v| v.to_string())
            );
            non_mergeable_stake_accounts.push(*stake_account_address);
        } else {
            // will be funded as one merged account
            let req = program
                .request()
                .accounts(validator_bonds::accounts::MergeStake {
                    config: *config_address,
                    stake_history: stake_history_sysvar_id,
                    clock: clock_sysvar_id,
                    source_stake: *stake_account_address,
                    destination_stake,
                    staker_authority: *staker_authority,
                    stake_program: stake_program_id,
                    program: validator_bonds_id,
                    event_authority: find_event_authority().0,
                })
                .args(validator_bonds::instruction::MergeStake {
                    merge_args: MergeStakeArgs {
                        settlement: *settlement_address,
                    },
                });
            groups.push(group(
                format!("merge {stake_account_address}"),
                req.instructions(),
            )?);
        }
    }
    Ok((groups, non_mergeable_stake_accounts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use solana_stake_interface::stake_flags::StakeFlags;
    use solana_stake_interface::state::{Authorized, Delegation, Lockup, Meta, Stake};

    const SOL: u64 = 1_000_000_000;
    // minimum delegation (1 SOL) + rent exemption, matching `minimal_stake_lamports` used by the
    // funding pipeline.
    const MIN: u64 = SOL + STAKE_ACCOUNT_PSEUDO_RENT_EXEMPT_RESERVE;

    #[allow(deprecated)]
    fn initialized_stake(staker: Pubkey, withdrawer: Pubkey) -> StakeStateV2 {
        StakeStateV2::Initialized(Meta {
            rent_exempt_reserve: STAKE_ACCOUNT_PSEUDO_RENT_EXEMPT_RESERVE,
            authorized: Authorized { staker, withdrawer },
            lockup: Lockup::default(),
        })
    }

    #[test]
    fn funded_claimable_sums_only_accounts_for_the_staker_authority() {
        let staker = Pubkey::new_unique();
        let other_staker = Pubkey::new_unique();
        let withdrawer = Pubkey::new_unique();
        let accounts: CollectedStakeAccounts = vec![
            // two accounts funded to `staker`: claimable is balance minus the min buffer each
            (
                Pubkey::new_unique(),
                5 * SOL + MIN,
                initialized_stake(staker, withdrawer),
            ),
            (
                Pubkey::new_unique(),
                3 * SOL + MIN,
                initialized_stake(staker, withdrawer),
            ),
            // belongs to a different settlement -> must be ignored
            (
                Pubkey::new_unique(),
                9 * SOL + MIN,
                initialized_stake(other_staker, withdrawer),
            ),
        ];
        assert_eq!(
            settlement_funded_claimable_lamports(&staker, &VOTE, &accounts, MIN, &at_epoch()),
            8 * SOL
        );
    }

    #[test]
    fn funded_claimable_is_zero_when_no_matching_stake_accounts() {
        let staker = Pubkey::new_unique();
        let withdrawer = Pubkey::new_unique();
        let accounts: CollectedStakeAccounts = vec![(
            Pubkey::new_unique(),
            10 * SOL,
            initialized_stake(Pubkey::new_unique(), withdrawer),
        )];
        assert_eq!(
            settlement_funded_claimable_lamports(&staker, &VOTE, &accounts, MIN, &at_epoch()),
            0
        );
        assert_eq!(
            settlement_funded_claimable_lamports(&staker, &VOTE, &vec![], MIN, &at_epoch()),
            0
        );
    }

    #[test]
    fn funded_claimable_saturates_for_dust_below_the_min_buffer() {
        // an account holding less than the min buffer contributes 0 (saturating_sub), never panics
        let staker = Pubkey::new_unique();
        let withdrawer = Pubkey::new_unique();
        let accounts: CollectedStakeAccounts = vec![(
            Pubkey::new_unique(),
            MIN / 2,
            initialized_stake(staker, withdrawer),
        )];
        assert_eq!(
            settlement_funded_claimable_lamports(&staker, &VOTE, &accounts, MIN, &at_epoch()),
            0
        );
    }

    #[test]
    fn stake_account_size_matches_what_the_program_allocates() {
        assert_eq!(std::mem::size_of::<StakeStateV2>(), 200);
    }

    const EPOCH: u64 = 1014;
    const VOTE: Pubkey = Pubkey::new_from_array([7; 32]);

    fn funded_delegation(
        staker: Pubkey,
        voter_pubkey: Pubkey,
        activation_epoch: u64,
        deactivation_epoch: u64,
        lockup: Lockup,
    ) -> StakeStateV2 {
        StakeStateV2::Stake(
            Meta {
                rent_exempt_reserve: STAKE_ACCOUNT_PSEUDO_RENT_EXEMPT_RESERVE,
                authorized: Authorized {
                    staker,
                    withdrawer: Pubkey::new_unique(),
                },
                lockup,
            },
            Stake {
                delegation: Delegation {
                    voter_pubkey,
                    stake: 10 * SOL,
                    activation_epoch,
                    deactivation_epoch,
                    ..Delegation::default()
                },
                ..Stake::default()
            },
            StakeFlags::empty(),
        )
    }

    // only accounts that can pay the settlement's claims count as its funding
    #[test]
    fn funded_claimable_counts_only_accounts_that_can_pay_claims() {
        let staker = Pubkey::new_unique();
        let account = |lamports: u64, state: StakeStateV2| (Pubkey::new_unique(), lamports, state);
        let accounts: CollectedStakeAccounts = vec![
            // deactivated stake of the vote account: counts
            account(
                2 * SOL + MIN,
                funded_delegation(staker, VOTE, EPOCH - 5, EPOCH - 2, Lockup::default()),
            ),
            // active stake: cannot pay claims
            account(
                40 * SOL + MIN,
                funded_delegation(staker, VOTE, EPOCH - 5, u64::MAX, Lockup::default()),
            ),
            // still deactivating: cannot pay claims yet
            account(
                30 * SOL + MIN,
                funded_delegation(staker, VOTE, EPOCH - 5, EPOCH, Lockup::default()),
            ),
            // deactivated but delegated to another vote account
            account(
                20 * SOL + MIN,
                funded_delegation(
                    staker,
                    Pubkey::new_unique(),
                    EPOCH - 5,
                    EPOCH - 2,
                    Lockup::default(),
                ),
            ),
            // deactivated but locked
            account(
                10 * SOL + MIN,
                funded_delegation(
                    staker,
                    VOTE,
                    EPOCH - 5,
                    EPOCH - 2,
                    Lockup {
                        epoch: EPOCH + 1,
                        ..Lockup::default()
                    },
                ),
            ),
        ];
        assert_eq!(
            settlement_funded_claimable_lamports(&staker, &VOTE, &accounts, MIN, &at_epoch()),
            2 * SOL
        );
    }

    fn delegated_between(activation_epoch: u64, deactivation_epoch: u64) -> StakeStateV2 {
        StakeStateV2::Stake(
            Meta::default(),
            Stake {
                delegation: Delegation {
                    stake: 10 * SOL,
                    activation_epoch,
                    deactivation_epoch,
                    ..Delegation::default()
                },
                ..Stake::default()
            },
            StakeFlags::empty(),
        )
    }

    // An empty StakeHistory makes Agave report the delegation verbatim, so the epochs alone drive it.
    fn at_epoch() -> StakeActivation {
        StakeActivation {
            clock: solana_sdk::clock::Clock {
                epoch: EPOCH,
                ..Default::default()
            },
            stake_history: solana_stake_interface::stake_history::StakeHistory::default(),
            new_rate_activation_epoch: Some(EPOCH - 1),
        }
    }

    #[test]
    fn delegated_amount_of_an_active_account_is_the_delegation() {
        let state = delegated_between(EPOCH - 1, u64::MAX);
        assert_eq!(get_delegated_amount(&state, &at_epoch()), 10 * SOL);
    }

    #[test]
    fn delegated_amount_of_an_activating_account_is_the_delegation() {
        let state = delegated_between(EPOCH, u64::MAX);
        assert_eq!(get_delegated_amount(&state, &at_epoch()), 10 * SOL);
    }

    // Adding `deactivating` reported 20 SOL for this 10 SOL account, hiding its free lamports.
    #[test]
    fn delegated_amount_of_a_cooling_account_is_not_doubled() {
        let state = delegated_between(EPOCH - 1, EPOCH);
        assert_eq!(get_delegated_amount(&state, &at_epoch()), 10 * SOL);
    }

    #[test]
    fn delegated_amount_of_a_non_delegated_account_is_zero() {
        let state = initialized_stake(Pubkey::new_unique(), Pubkey::new_unique());
        assert_eq!(get_delegated_amount(&state, &at_epoch()), 0);
    }

    #[tokio::test]
    async fn merge_groups_skip_a_repeated_source_and_the_destination() {
        let rpc_client = Arc::new(RpcClient::new("http://localhost:8899".to_string()));
        let program =
            validator_bonds_common::get_validator_bonds_program(rpc_client, None).unwrap();
        let state = initialized_stake(Pubkey::new_unique(), Pubkey::new_unique());
        let destination: CollectedStakeAccount = (Pubkey::new_unique(), SOL, state);
        let source: CollectedStakeAccount = (Pubkey::new_unique(), SOL, state);

        let (groups, non_mergeable) = prepare_merge_instructions(
            vec![&source, &destination, &source],
            destination.0,
            destination.1,
            StakeAccountStateType::Initialized,
            &Pubkey::new_unique(),
            None,
            &program,
            &Pubkey::new_unique(),
            &Pubkey::new_unique(),
            &at_epoch(),
        )
        .await
        .unwrap();

        assert_eq!(non_mergeable, vec![]);
        assert_eq!(
            groups
                .iter()
                .map(|g| g.id().to_string())
                .collect::<Vec<_>>(),
            vec![format!("merge {}", source.0)]
        );
        assert_eq!(groups[0].instructions().len(), 1);
    }

    #[tokio::test]
    async fn merge_groups_leave_a_source_larger_than_the_destination() {
        let rpc_client = Arc::new(RpcClient::new("http://localhost:8899".to_string()));
        let program =
            validator_bonds_common::get_validator_bonds_program(rpc_client, None).unwrap();
        let state = initialized_stake(Pubkey::new_unique(), Pubkey::new_unique());
        let destination: CollectedStakeAccount = (Pubkey::new_unique(), 2 * SOL, state);
        let smaller: CollectedStakeAccount = (Pubkey::new_unique(), SOL, state);
        let equal: CollectedStakeAccount = (Pubkey::new_unique(), 2 * SOL, state);
        let larger: CollectedStakeAccount = (Pubkey::new_unique(), 3 * SOL, state);

        let (groups, non_mergeable) = prepare_merge_instructions(
            vec![&smaller, &larger, &equal],
            destination.0,
            destination.1,
            StakeAccountStateType::Initialized,
            &Pubkey::new_unique(),
            None,
            &program,
            &Pubkey::new_unique(),
            &Pubkey::new_unique(),
            &at_epoch(),
        )
        .await
        .unwrap();

        assert_eq!(non_mergeable, vec![larger.0]);
        assert_eq!(
            groups
                .iter()
                .map(|g| g.id().to_string())
                .collect::<Vec<_>>(),
            vec![format!("merge {}", smaller.0), format!("merge {}", equal.0)]
        );
    }

    #[test]
    fn merge_plan_picks_the_largest_account_per_state() {
        let (staker, withdrawer) = (Pubkey::new_unique(), Pubkey::new_unique());
        let initialized = initialized_stake(staker, withdrawer);
        let active = delegated_between(EPOCH - 1, u64::MAX);
        let small_init: CollectedStakeAccount = (Pubkey::new_unique(), SOL, initialized);
        let large_init: CollectedStakeAccount = (Pubkey::new_unique(), 5 * SOL, initialized);
        let lone_active: CollectedStakeAccount = (Pubkey::new_unique(), 9 * SOL, active);
        let mid_init: CollectedStakeAccount = (Pubkey::new_unique(), 3 * SOL, initialized);
        let accounts = vec![small_init, lone_active, large_init, mid_init];

        let plan = plan_merges_into_largest(&accounts, &at_epoch());

        // the active account is alone in its state, nothing to merge it with
        assert_eq!(plan.len(), 1);
        let (destination, state_type, sources) = &plan[0];
        assert_eq!(destination.0, large_init.0);
        assert_eq!(*state_type, StakeAccountStateType::Initialized);
        assert_eq!(
            sources.iter().map(|s| s.0).collect::<Vec<_>>(),
            vec![small_init.0, mid_init.0]
        );
        assert!(sources.iter().all(|s| s.1 <= destination.1));
    }

    #[test]
    fn merge_plan_keeps_the_first_of_equal_accounts_as_destination() {
        let state = initialized_stake(Pubkey::new_unique(), Pubkey::new_unique());
        let first: CollectedStakeAccount = (Pubkey::new_unique(), 2 * SOL, state);
        let second: CollectedStakeAccount = (Pubkey::new_unique(), 2 * SOL, state);
        let accounts = vec![first, second];

        let plan = plan_merges_into_largest(&accounts, &at_epoch());

        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].0 .0, first.0);
        assert_eq!(
            plan[0].2.iter().map(|s| s.0).collect::<Vec<_>>(),
            vec![second.0]
        );
    }
}
