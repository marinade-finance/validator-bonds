import { solToLamports } from '@marinade.finance/ts-common'
import {
  fundBondInstruction,
  getConfig,
  getRentExemptStake,
  minimalSizeStakeAccount,
} from '@marinade.finance/validator-bonds-sdk'
import {
  instanceOfWallet,
  parsePubkey,
  parseWalletOrPubkeyOption,
  transaction,
} from '@marinade.finance/web3js-1x'
import { Authorized, Keypair, StakeProgram } from '@solana/web3.js'
import BN from 'bn.js'

import { failIfUnexpectedFundingError } from './fundBond'
import { printBondTipBannerFromContext } from '../../bondTipBanner'
import {
  recordAmountLamports,
  recordResolvedAccounts,
  setProgramTelemetryFields,
} from '../../cliUsage'
import {
  FUND_BOND_WITH_SOL_LIMIT_UNITS,
  computeUnitLimitOption,
} from '../../computeUnits'
import { getCliContext } from '../../context'
import {
  assertBondConfig,
  executeTxHandleErrors,
  formatToSol,
  getBondFromAddress,
  txOutcomeMessage,
} from '../../utils'

import type {
  Wallet,
  Wallet as WalletInterface,
} from '@marinade.finance/web3js-1x'
import type { PublicKey, Signer } from '@solana/web3.js'
import type { Command } from 'commander'

export function configureFundBondWithSol(program: Command): Command {
  return setProgramTelemetryFields(program.command('fund-bond-sol'), {
    accountField: 'account',
  })
    .description(
      'Funding a bond account with amount of SOL. ' +
        'The command creates a stake account, transfers SOLs to it and delegates it to bond.',
    )
    .argument(
      '<bond-or-vote>',
      'Address of the bond account or vote account.',
      parsePubkey,
    )
    .requiredOption(
      '--amount <number>',
      'Number of SOLs to be funded to bond account.',
      n => parseFloat(n),
    )
    .option(
      '--from <keypair-or-ledger-or-pubkey>',
      'A wallet address where the SOL is transferred from. ' +
        '(default: wallet keypair)',
      parseWalletOrPubkeyOption,
    )
    .addOption(computeUnitLimitOption(FUND_BOND_WITH_SOL_LIMIT_UNITS))
}

export async function manageFundBondWithSol({
  address,
  config,
  amount,
  from,
  computeUnitLimit,
}: {
  address: PublicKey
  config?: PublicKey
  amount: number
  from?: WalletInterface | PublicKey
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

  const tx = await transaction(provider, wallet)
  const signers: (Signer | Wallet)[] = [wallet]

  from = from ?? wallet.publicKey
  if (instanceOfWallet(from)) {
    signers.push(from)
    from = from.publicKey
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

  const configData = await getConfig(program, config)
  const rentExemptStake = await getRentExemptStake(provider)
  // must clear the program's pinned-reserve floor as well as the live delegation floor
  const minimalAmountToFund = BN.max(
    minimalSizeStakeAccount(configData.minimumStakeLamports),
    configData.minimumStakeLamports.add(new BN(rentExemptStake)),
  )
  if (!Number.isFinite(amount)) {
    throw new Error(`Provided amount ${amount} SOL is not a valid number.`)
  }
  const amountLamports = new BN(solToLamports(amount).toString())
  recordAmountLamports(amountLamports.toString())
  if (amountLamports.lt(minimalAmountToFund)) {
    throw new Error(
      `Provided amount ${amount} SOL is lower than minimal amount ` +
        'that is permitted to be funded. Minimal is ' +
        `${formatToSol(minimalAmountToFund)}. ` +
        'Please, use a bigger number of SOLs for funding.',
    )
  }
  if (amountLamports.gt(new BN(Number.MAX_SAFE_INTEGER))) {
    throw new Error(
      `Provided amount ${amount} SOL cannot be safely converted ` +
        'to number of lamports. Please, use a lower number.',
    )
  }
  let stakeAccount: Keypair | PublicKey = Keypair.generate()
  signers.push(stakeAccount)
  stakeAccount = stakeAccount.publicKey
  recordResolvedAccounts({
    bondAccount: bondAccountAddress,
    voteAccount,
    configAccount: config,
    stakeAccount,
  })
  const createStakeAccountIx = StakeProgram.createAccount({
    fromPubkey: from,
    stakePubkey: stakeAccount,
    authorized: new Authorized(from, from),
    lamports: amountLamports.toNumber(),
    lockup: undefined,
  })
  // delegate fails with 0xc unless the created amount clears rent plus the 1 SOL minimum delegation
  const delegateStakeAccountIx = StakeProgram.delegate({
    stakePubkey: stakeAccount,
    authorizedPubkey: from,
    votePubkey: voteAccount,
  })
  const { instruction: fundBondIx, bondAccount } = await fundBondInstruction({
    program,
    bondAccount: bondAccountAddress,
    configAccount: config,
    voteAccount,
    stakeAccount,
    stakeAccountAuthority: from,
  })
  tx.add(createStakeAccountIx, delegateStakeAccountIx, fundBondIx)

  logger.info(
    `Funding bond account ${bondAccount.toBase58()} of vote account ${voteAccount.toBase58()} ` +
      `with ${amount} SOL from wallet ${from.toBase58()}`,
  )
  try {
    await executeTxHandleErrors({
      connection: provider.connection,
      transaction: tx,
      errMessage: `Failed to fund bond account ${bondAccount.toBase58()} with ${amount} from ${from.toBase58()}`,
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
          `with amount ${amount} from ${from.toBase58()}`,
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
