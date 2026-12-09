import { type LoggerWrapper } from '@marinade.finance/ts-common'
import {
  bondsWithdrawerAuthority,
  fundBondInstruction,
} from '@marinade.finance/validator-bonds-sdk'
import {
  getStakeAccount,
  instanceOfWallet,
  parsePubkey,
  parsePubkeyOrPubkeyFromWallet,
  parseWalletOrPubkeyOption,
  transaction,
} from '@marinade.finance/web3js-1x'

import { printBondTipBannerFromContext } from '../../bondTipBanner'
import {
  recordResolvedAccounts,
  setProgramTelemetryFields,
} from '../../cliUsage'
import {
  FUND_BOND_LIMIT_UNITS,
  computeUnitLimitOption,
} from '../../computeUnits'
import { getCliContext } from '../../context'
import {
  assertBondConfig,
  executeTxHandleErrors,
  getBondFromAddress,
  isExpectedAnchorTransactionError,
  txOutcomeMessage,
} from '../../utils'

import type {
  Wallet as WalletInterface,
  Provider,
  Wallet,
} from '@marinade.finance/web3js-1x'
import type { PublicKey, Signer } from '@solana/web3.js'
import type { Command } from 'commander'

export function configureFundBond(program: Command): Command {
  return setProgramTelemetryFields(program.command('fund-bond'), {
    accountField: 'account',
  })
    .description(
      'Funding a bond account with amount of SOL within a stake account.',
    )
    .argument(
      '<bond-or-vote>',
      'Address of the bond account or vote account.',
      parsePubkey,
    )
    .requiredOption(
      '--stake-account <pubkey>',
      'Stake account that is used to fund the bond account',
      parsePubkeyOrPubkeyFromWallet,
    )
    .option(
      '--stake-authority <keypair-or-ledger-or-pubkey>',
      'Stake account authority (probably the withdrawer authority) ' +
        'that is permitted to sign stake account authority changes. ' +
        '(default: wallet keypair)',
      parseWalletOrPubkeyOption,
    )
    .addOption(computeUnitLimitOption(FUND_BOND_LIMIT_UNITS))
}

export async function manageFundBond({
  address,
  config,
  stakeAccount,
  stakeAuthority,
  computeUnitLimit,
}: {
  address: PublicKey
  config?: PublicKey
  stakeAccount: PublicKey
  stakeAuthority?: WalletInterface | PublicKey
  computeUnitLimit: number
}) {
  const {
    program,
    programId,
    provider,
    logger,
    computeUnitPrice,
    simulate,
    printOnly,
    wallet,
    confirmationFinality,
    confirmWaitTime,
    skipPreflight,
  } = getCliContext()

  const tx = await transaction(provider)
  const signers: (Signer | Wallet)[] = [wallet]

  stakeAuthority = stakeAuthority ?? wallet.publicKey
  if (instanceOfWallet(stakeAuthority)) {
    signers.push(stakeAuthority)
    stakeAuthority = stakeAuthority.publicKey
  }

  const bondAccountData = await getBondFromAddress({
    program,
    address,
    config,
    logger,
  })
  const bondAccountAddress = bondAccountData.publicKey
  assertBondConfig({
    bondAccount: bondAccountAddress,
    bondConfig: bondAccountData.account.data.config,
    expectedConfig: config,
  })
  config = bondAccountData.account.data.config
  const voteAccount = bondAccountData.account.data.voteAccount
  recordResolvedAccounts({
    bondAccount: bondAccountAddress,
    voteAccount,
    configAccount: config,
    stakeAccount,
  })

  const { instruction, bondAccount } = await fundBondInstruction({
    program,
    bondAccount: bondAccountAddress,
    configAccount: config,
    voteAccount,
    stakeAccount,
    stakeAccountAuthority: stakeAuthority,
  })
  tx.add(instruction)

  logger.info(`Funding bond account ${bondAccount.toBase58()}`)
  try {
    await executeTxHandleErrors({
      connection: provider.connection,
      transaction: tx,
      errMessage: `Failed to fund bond account ${bondAccount.toBase58()}`,
      signers,
      logger,
      computeUnitLimit,
      computeUnitPrice,
      simulate,
      printOnly,
      confirmOpts: confirmationFinality,
      confirmWaitTime,
      sendOpts: { skipPreflight },
    })
    logger.info(
      txOutcomeMessage(
        simulate || printOnly,
        `Bond account ${bondAccount.toBase58()} successfully funded ` +
          `with stake account ${stakeAccount.toBase58()}`,
      ),
    )
  } catch (err) {
    await failIfUnexpectedFundingError({
      err,
      logger,
      provider,
      config,
      programId,
      stakeAccount,
      bondAccount,
    })
  }
  await printBondTipBannerFromContext({ voteAccount })
}

export async function failIfUnexpectedFundingError({
  err,
  logger,
  provider,
  config,
  programId,
  stakeAccount,
  bondAccount,
}: {
  err: unknown
  logger: LoggerWrapper
  provider: Provider
  config: PublicKey
  programId: PublicKey | undefined
  stakeAccount: PublicKey
  bondAccount: PublicKey
}) {
  if (
    isExpectedAnchorTransactionError(
      err,
      'wrong withdrawer authority of the stake account',
    )
  ) {
    // it could be a stake account that's already funded, let's check it
    const [bondsWithdrawerAuth] = bondsWithdrawerAuthority(config, programId)
    const stakeAccountData = await getStakeAccount(
      provider.connection,
      stakeAccount,
    )
    if (stakeAccountData.withdrawer?.equals(bondsWithdrawerAuth)) {
      logger.debug(
        `Bonds withdrawer authority '${bondsWithdrawerAuth.toBase58()}' for config '${config.toBase58()}' and program id '${programId?.toBase58()}'`,
      )
      logger.info(
        `The stake account ${stakeAccount.toBase58()} is ALREADY funded ` +
          `to bond account ${bondAccount.toBase58()}.`,
      )
      return
    }
  }
  throw err
}
