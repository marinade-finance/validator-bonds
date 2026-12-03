import { logWarn } from '@marinade.finance/ts-common'
import { getVoteAccount } from '@marinade.finance/web3js-1x'
import {
  Keypair,
  PublicKey,
  SYSVAR_CLOCK_PUBKEY,
  SYSVAR_STAKE_HISTORY_PUBKEY,
  StakeProgram,
  SystemProgram,
  VoteProgram,
} from '@solana/web3.js'

import { getBond, getWithdrawRequest } from '../api'
import {
  bondAddress,
  withdrawRequestAddress,
  MARINADE_CONFIG_ADDRESS,
  bondsWithdrawerAuthority,
} from '../sdk'
import { anchorProgramWalletPubkey, checkAndGetBondAddress } from '../utils'

import type { ValidatorBondsProgram, WithdrawRequest } from '../sdk'
import type { Wallet as WalletInterface } from '@coral-xyz/anchor/dist/cjs/provider'
import type { LoggerPlaceholder } from '@marinade.finance/ts-common'
import type { Signer, TransactionInstruction } from '@solana/web3.js'

/**
 * Generate instruction to withdraw amount defined within the withdraw request.
 * Only bond authority or validator identity of vote account voter pubkey can do this.
 * Withdrawing requires stake account that is attributed to the withdrawer.
 * Withdrawing is possible only when lockup time elapses (configured in config)
 * from the withdraw request creation.
 *
 * Default withdrawer is validator identity pubkey of the vote account,
 * or the authority when the vote account is closed, zeroed or not owned by the vote program.
 */
export async function claimWithdrawRequestInstruction({
  program,
  withdrawRequestAccount,
  bondAccount,
  configAccount,
  voteAccount,
  stakeAccount,
  authority = anchorProgramWalletPubkey(program),
  splitStakeRentPayer = anchorProgramWalletPubkey(program),
  withdrawer,
  logger,
}: {
  program: ValidatorBondsProgram
  withdrawRequestAccount?: PublicKey
  bondAccount?: PublicKey
  configAccount?: PublicKey
  voteAccount?: PublicKey
  stakeAccount: PublicKey
  authority?: PublicKey | Keypair | Signer | WalletInterface // signer
  splitStakeRentPayer?: PublicKey | Keypair | Signer | WalletInterface // signer
  withdrawer?: PublicKey
  logger?: LoggerPlaceholder
}): Promise<{
  instruction: TransactionInstruction
  splitStakeAccount: Keypair
  withdrawRequestAccount: PublicKey
  voteAccount: PublicKey
  bondAccount: PublicKey
}> {
  if (
    configAccount !== undefined &&
    voteAccount !== undefined &&
    bondAccount === undefined
  ) {
    bondAccount = bondAddress(configAccount, voteAccount, program.programId)[0]
  }
  let withdrawRequestData: WithdrawRequest | undefined
  if (
    withdrawRequestAccount !== undefined &&
    (bondAccount === undefined || voteAccount === undefined)
  ) {
    withdrawRequestData = await getWithdrawRequest(
      program,
      withdrawRequestAccount,
    )
    bondAccount = bondAccount ?? withdrawRequestData.bond
    voteAccount = voteAccount ?? withdrawRequestData.voteAccount
  }
  if (bondAccount !== undefined && withdrawRequestAccount === undefined) {
    withdrawRequestAccount = withdrawRequestAddress(
      bondAccount,
      program.programId,
    )[0]
  }
  if (
    bondAccount !== undefined &&
    (voteAccount === undefined || configAccount === undefined)
  ) {
    const bondData = await getBond(program, bondAccount)
    voteAccount = voteAccount ?? bondData.voteAccount
    configAccount = configAccount ?? bondData.config
  }

  if (voteAccount === undefined) {
    throw new Error(
      'voteAccount not provided and could not be derived from other parameters',
    )
  }
  if (withdrawRequestAccount === undefined) {
    throw new Error(
      'claimWithdrawRequest: ' +
        'withdrawRequestAccount not provided and could not be derived from other parameters',
    )
  }
  if (!configAccount) {
    logWarn(
      logger,
      'claimWithdrawRequest SDK: config is not provided, using default config address: ' +
        MARINADE_CONFIG_ADDRESS.toBase58(),
    )
    configAccount = MARINADE_CONFIG_ADDRESS
  }
  bondAccount = checkAndGetBondAddress({
    bond: bondAccount,
    config: configAccount,
    voteAccount,
    programId: program.programId,
  })

  authority = authority instanceof PublicKey ? authority : authority.publicKey
  if (withdrawer === undefined) {
    withdrawRequestData =
      withdrawRequestData ??
      (await getWithdrawRequest(program, withdrawRequestAccount))
    const voteAccountInfo = await program.provider.connection.getAccountInfo(
      withdrawRequestData.voteAccount,
    )
    const nodePubkey = voteAccountInfo?.owner.equals(VoteProgram.programId)
      ? (await getVoteAccount(program, withdrawRequestData.voteAccount)).account
          .data.nodePubkey
      : undefined
    withdrawer =
      nodePubkey === undefined || nodePubkey.equals(PublicKey.default)
        ? authority
        : nodePubkey
  }

  splitStakeRentPayer =
    splitStakeRentPayer instanceof PublicKey
      ? splitStakeRentPayer
      : splitStakeRentPayer.publicKey
  const splitStakeAccount = Keypair.generate()

  const instruction = await program.methods
    .claimWithdrawRequest()
    .accountsPartial({
      config: configAccount,
      bond: bondAccount,
      voteAccount,
      withdrawRequest: withdrawRequestAccount,
      bondsWithdrawerAuthority: bondsWithdrawerAuthority(
        configAccount,
        program.programId,
      )[0],
      stakeAccount,
      withdrawer,
      splitStakeAccount: splitStakeAccount.publicKey,
      authority,
      splitStakeRentPayer,
      stakeHistory: SYSVAR_STAKE_HISTORY_PUBKEY,
      stakeProgram: StakeProgram.programId,
      systemProgram: SystemProgram.programId,
      clock: SYSVAR_CLOCK_PUBKEY,
    })
    .instruction()
  return {
    instruction,
    withdrawRequestAccount,
    splitStakeAccount,
    voteAccount,
    bondAccount,
  }
}
