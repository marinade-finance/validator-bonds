use crate::error::ErrorCode;
use crate::events::settlement::CancelSettlementEvent;
use crate::instructions::withdraw_refund_stake_account;
use crate::state::bond::Bond;
use crate::state::config::Config;
use crate::state::settlement::Settlement;
use crate::state::settlement_claims::SettlementClaims;
use anchor_lang::prelude::*;
use anchor_spl::stake::Stake;
use solana_stake_interface::sysvar::stake_history;

/// Cancel Settlement by closing the settlement account.
/// Whoever can close Settlement by 'close_settlement' when the epoch expires.
#[event_cpi]
#[derive(Accounts)]
pub struct CancelSettlement<'info> {
    #[account(
        mut,
        constraint = config.operator_authority == authority.key() ||
                     config.pause_authority == authority.key() @ ErrorCode::OperatorAndPauseAuthorityMismatch,
    )]
    pub config: Box<Account<'info, Config>>,

    #[account(
        has_one = config @ ErrorCode::ConfigAccountMismatch,
        seeds = [
            b"bond_account",
            config.key().as_ref(),
            bond.vote_account.as_ref(),
        ],
        bump = bond.bump,
    )]
    pub bond: Box<Account<'info, Bond>>,

    /// settlement to close whenever the operator decides
    #[account(
        mut,
        close = rent_collector,
        has_one = bond @ ErrorCode::BondAccountMismatch,
        seeds = [
            b"settlement_account",
            bond.key().as_ref(),
            settlement.merkle_root.as_ref(),
            settlement.epoch_created_for.to_le_bytes().as_ref(),
        ],
        bump = settlement.bumps.pda,
    )]
    pub settlement: Box<Account<'info, Settlement>>,

    #[account(
        mut,
        close = rent_collector,
        has_one = settlement @ ErrorCode::BondAccountMismatch,
        seeds = [
            b"claims_account",
            settlement.key().as_ref(),
        ],
        bump = settlement.bumps.settlement_claims,
    )]
    pub settlement_claims: Box<Account<'info, SettlementClaims>>,

    /// Cancelling is permitted only to emergency or operator authority
    pub authority: Signer<'info>,

    /// CHECK: PDA
    #[account(
        seeds = [
            b"bonds_authority",
            config.key().as_ref(),
        ],
        bump = config.bonds_withdrawer_authority_bump
    )]
    pub bonds_withdrawer_authority: UncheckedAccount<'info>,

    /// CHECK: named by the signing operator or pause authority
    #[account(mut)]
    pub rent_collector: UncheckedAccount<'info>,

    /// CHECK: named by the signing operator or pause authority
    #[account(mut)]
    pub split_rent_collector: UncheckedAccount<'info>,

    /// CHECK: deserialization in code only when needed
    /// The stake account is funded to the settlement and credited to the bond's validator vote account.
    /// The lamports are utilized to pay back the rent exemption of the split_stake_account
    #[account(mut)]
    pub split_rent_refund_account: UncheckedAccount<'info>,

    pub clock: Sysvar<'info, Clock>,

    pub stake_program: Program<'info, Stake>,

    /// CHECK: have no CPU budget to parse
    #[account(address = stake_history::ID)]
    pub stake_history: UncheckedAccount<'info>,
}

impl CancelSettlement<'_> {
    pub fn process(ctx: Context<CancelSettlement>) -> Result<()> {
        // the pause contains a compromised operator key, so only the pause authority cancels then
        require!(
            !ctx.accounts.config.paused
                || ctx.accounts.authority.key() == ctx.accounts.config.pause_authority,
            ErrorCode::ProgramIsPaused
        );

        if ctx.accounts.settlement.split_rent_collector.is_some() {
            withdraw_refund_stake_account(
                &ctx.accounts.split_rent_refund_account,
                &ctx.accounts.bonds_withdrawer_authority,
                &ctx.accounts.bond,
                &ctx.accounts.stake_program,
                &ctx.accounts.split_rent_collector,
                &ctx.accounts.settlement,
                &ctx.accounts.clock,
                &ctx.accounts.stake_history,
                &ctx.accounts.config,
            )?;
        }

        emit_cpi!(CancelSettlementEvent {
            bond: ctx.accounts.settlement.bond.key(),
            settlement: ctx.accounts.settlement.key(),
            settlement_epoch: ctx.accounts.settlement.epoch_created_for,
            merkle_root: ctx.accounts.settlement.merkle_root,
            max_total_claim: ctx.accounts.settlement.max_total_claim,
            max_merkle_nodes: ctx.accounts.settlement.max_merkle_nodes,
            lamports_funded: ctx.accounts.settlement.lamports_funded,
            lamports_claimed: ctx.accounts.settlement.lamports_claimed,
            merkle_nodes_claimed: ctx.accounts.settlement.merkle_nodes_claimed,
            rent_collector: ctx.accounts.rent_collector.key(),
            split_rent_collector: ctx
                .accounts
                .settlement
                .split_rent_collector
                .map(|_| ctx.accounts.split_rent_collector.key()),
            split_rent_refund: ctx
                .accounts
                .settlement
                .split_rent_collector
                .map(|_| ctx.accounts.split_rent_refund_account.key()),
            authority: ctx.accounts.authority.key(),
        });

        Ok(())
    }
}
