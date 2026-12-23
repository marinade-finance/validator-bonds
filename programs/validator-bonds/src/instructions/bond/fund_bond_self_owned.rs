use crate::checks::{
    check_stake_exist_and_activating_or_activated,
    check_stake_is_initialized_with_withdrawer_authority, check_stake_is_not_locked,
    check_stake_valid_delegation,
};
use crate::constants::BOND_SEED;
use crate::error::ErrorCode;
use crate::events::bond::FundBondEvent;
use crate::state::bond::Bond;
use crate::state::config::Config;
use anchor_lang::prelude::*;
use anchor_spl::stake::{authorize, Authorize, Stake, StakeAccount};
use solana_stake_interface::state::StakeAuthorize;

/// Permissionless funding of a stake account whose withdrawer authority is the bond account itself.
#[event_cpi]
#[derive(Accounts)]
pub struct FundBondSelfOwned<'info> {
    pub config: Account<'info, Config>,

    /// bond account that is the withdrawer authority of the stake account
    #[account(
        has_one = config @ ErrorCode::ConfigAccountMismatch,
        seeds = [
            b"bond_account",
            config.key().as_ref(),
            bond.vote_account.as_ref()
        ],
        bump = bond.bump,
    )]
    pub bond: Account<'info, Bond>,

    /// CHECK: PDA
    /// new owner of the stake_account, it's the bonds withdrawer authority
    #[account(
        seeds = [
            b"bonds_authority",
            config.key().as_ref(),
        ],
        bump = config.bonds_withdrawer_authority_bump,
    )]
    pub bonds_withdrawer_authority: UncheckedAccount<'info>,

    /// stake account owned by the bond account to be funded to the bond
    #[account(mut)]
    pub stake_account: Account<'info, StakeAccount>,

    pub clock: Sysvar<'info, Clock>,

    pub stake_history: Sysvar<'info, StakeHistory>,

    pub stake_program: Program<'info, Stake>,
}

impl FundBondSelfOwned<'_> {
    pub fn process(ctx: Context<FundBondSelfOwned>) -> Result<()> {
        require!(!ctx.accounts.config.paused, ErrorCode::ProgramIsPaused);

        check_stake_is_initialized_with_withdrawer_authority(
            &ctx.accounts.stake_account,
            &ctx.accounts.bond.key(),
            "stake_account",
        )?;
        check_stake_is_not_locked(
            &ctx.accounts.stake_account,
            &ctx.accounts.clock,
            "stake_account",
        )?;
        check_stake_exist_and_activating_or_activated(
            &ctx.accounts.stake_account,
            ctx.accounts.clock.epoch,
            &ctx.accounts.stake_history,
        )?;
        check_stake_valid_delegation(&ctx.accounts.stake_account, &ctx.accounts.bond.vote_account)?;

        let config_key = ctx.accounts.config.key();
        let bond_seeds: &[&[u8]] = &[
            BOND_SEED,
            config_key.as_ref(),
            ctx.accounts.bond.vote_account.as_ref(),
            &[ctx.accounts.bond.bump],
        ];
        // staker first: once the withdrawer moves, the bond can no longer sign for the stake account
        for stake_authorize in [StakeAuthorize::Staker, StakeAuthorize::Withdrawer] {
            authorize(
                CpiContext::new_with_signer(
                    ctx.accounts.stake_program.key(),
                    Authorize {
                        stake: ctx.accounts.stake_account.to_account_info(),
                        authorized: ctx.accounts.bond.to_account_info(),
                        new_authorized: ctx.accounts.bonds_withdrawer_authority.to_account_info(),
                        clock: ctx.accounts.clock.to_account_info(),
                    },
                    &[bond_seeds],
                ),
                stake_authorize,
                None,
            )?;
        }

        msg!(
            "Funded {} lamports of stake account owned by bond {}",
            ctx.accounts.stake_account.get_lamports(),
            ctx.accounts.bond.key()
        );
        emit_cpi!(FundBondEvent {
            bond: ctx.accounts.bond.key(),
            vote_account: ctx.accounts.bond.vote_account.key(),
            stake_account: ctx.accounts.stake_account.key(),
            stake_authority_signer: ctx.accounts.bond.key(),
            deposited_amount: ctx.accounts.stake_account.get_lamports(),
        });

        Ok(())
    }
}
