import { logWarn } from '@marinade.finance/ts-common'
import {
  StakeProgram,
  SYSVAR_CLOCK_PUBKEY,
  SYSVAR_STAKE_HISTORY_PUBKEY,
} from '@solana/web3.js'

import { getBond } from '../api'
import { MARINADE_CONFIG_ADDRESS, bondsWithdrawerAuthority } from '../sdk'
import { checkAndGetBondAddress } from '../utils'

import type { ValidatorBondsProgram } from '../sdk'
import type { LoggerPlaceholder } from '@marinade.finance/ts-common'
import type { PublicKey, TransactionInstruction } from '@solana/web3.js'

/**
 * Generate instruction to fund a stake account whose withdrawer authority
 * is the bond account address to that bond.
 * Permission-less operation, no signature required.
 */
export async function fundBondSelfOwnedInstruction({
  program,
  bondAccount,
  stakeAccount,
  configAccount,
  voteAccount,
  logger,
}: {
  program: ValidatorBondsProgram
  bondAccount?: PublicKey
  stakeAccount: PublicKey
  configAccount?: PublicKey
  voteAccount?: PublicKey
  logger?: LoggerPlaceholder
}): Promise<{
  instruction: TransactionInstruction
  bondAccount: PublicKey
}> {
  if (!bondAccount && !configAccount && voteAccount) {
    logWarn(
      logger,
      'fundBondSelfOwned SDK: config is not provided, using default address: ' +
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
  if (configAccount === undefined) {
    const bondData = await getBond(program, bondAccount)
    configAccount = bondData.config
  }

  const instruction = await program.methods
    .fundBondSelfOwned()
    .accountsPartial({
      config: configAccount,
      bond: bondAccount,
      bondsWithdrawerAuthority: bondsWithdrawerAuthority(
        configAccount,
        program.programId,
      )[0],
      stakeAccount,
      clock: SYSVAR_CLOCK_PUBKEY,
      stakeHistory: SYSVAR_STAKE_HISTORY_PUBKEY,
      stakeProgram: StakeProgram.programId,
    })
    .instruction()
  return {
    instruction,
    bondAccount,
  }
}
