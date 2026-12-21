import {
  findBondNonSettlementStakeAccounts,
  findStakeAccounts,
  fundBondSelfOwnedInstruction,
  refundBondBalanceInstruction,
} from '@marinade.finance/validator-bonds-sdk'
import { parsePubkey, transaction } from '@marinade.finance/web3js-1x'
import { createOption } from 'commander'

import {
  recordAmountLamports,
  recordResolvedAccounts,
  setProgramTelemetryFields,
} from '../../cliUsage'
import {
  FUND_BOND_SELF_OWNED_LIMIT_UNITS,
  REFUND_BOND_BALANCE_LIMIT_UNITS,
} from '../../computeUnits'
import { getCliContext } from '../../context'
import {
  formatToSol,
  getBondFromAddress,
  splitAndExecuteTxHandleErrors,
  txOutcomeMessage,
} from '../../utils'

import type { StakeAccountParsed } from '@marinade.finance/validator-bonds-sdk'
import type { ProgramAccountInfo, Wallet } from '@marinade.finance/web3js-1x'
import type { PublicKey, Signer, TransactionInstruction } from '@solana/web3.js'
import type { Command } from 'commander'

export function configureRefundBondBalance(program: Command): Command {
  return setProgramTelemetryFields(program.command('refund-bond-balance'), {
    accountField: 'account',
  })
    .description(
      'Recover what was sent to the bond account address: stake accounts whose withdrawer ' +
        'is the bond account are funded to the bond, and SOL above rent is moved onto ' +
        'a bond-funded stake account. ' +
        'The SOL becomes undelegated bond funding, withdrawable only via a withdraw request.',
    )
    .argument(
      '<bond-or-vote>',
      'Address of the bond account or vote account.',
      parsePubkey,
    )
    .option(
      '--stake-account <pubkey>',
      'Bond-funded stake account the lamports are credited to ' +
        '(default: the smallest bond-funded stake account)',
      parsePubkey,
    )
    .addOption(
      createOption(
        '--compute-unit-limit <number>',
        'Compute unit limit for the transaction ' +
          `(default: ${REFUND_BOND_BALANCE_LIMIT_UNITS} for the refund ` +
          `plus ${FUND_BOND_SELF_OWNED_LIMIT_UNITS} per funded stake account)`,
      ).argParser(v => parseInt(v, 10)),
    )
}

function isActivatingOrActive(stake: ProgramAccountInfo<StakeAccountParsed>) {
  return (
    stake.account.data.activationEpoch !== null &&
    !stake.account.data.isCoolingDown
  )
}

export async function manageRefundBondBalance({
  address,
  config,
  stakeAccount,
  computeUnitLimit,
}: {
  address: PublicKey
  config?: PublicKey
  stakeAccount?: PublicKey
  computeUnitLimit?: number
}) {
  const {
    program,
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

  const bondAccountData = await getBondFromAddress({
    program,
    address,
    config,
    logger,
  })
  const bondAccount = bondAccountData.publicKey
  config = bondAccountData.account.data.config
  const voteAccount = bondAccountData.account.data.voteAccount

  const bondAccountInfo = await provider.connection.getAccountInfo(bondAccount)
  if (bondAccountInfo === null) {
    throw new Error(`Bond account ${bondAccount.toBase58()} does not exist`)
  }
  const rentExempt =
    await provider.connection.getMinimumBalanceForRentExemption(
      bondAccountInfo.data.length,
    )
  const excessLamports = bondAccountInfo.lamports - rentExempt

  const bondOwnedStakes = []
  for (const stake of await findStakeAccounts({
    connection: provider.connection,
    withdrawer: bondAccount,
  })) {
    const { voter, isLockedUp } = stake.account.data
    const skipReason =
      voter === null
        ? 'not delegated'
        : !voter.equals(voteAccount)
          ? `delegated to another vote account ${voter.toBase58()}`
          : isLockedUp
            ? 'locked'
            : !isActivatingOrActive(stake)
              ? 'not activating or active'
              : undefined
    if (skipReason !== undefined) {
      logger.warn(
        `Skipping stake account ${stake.publicKey.toBase58()} owned by the bond account: ${skipReason}`,
      )
    } else {
      bondOwnedStakes.push(stake)
    }
  }

  if (excessLamports <= 0 && bondOwnedStakes.length === 0) {
    throw new Error(
      `Bond account ${bondAccount.toBase58()} has no lamports above ` +
        `the rent-exempt minimum of ${formatToSol(rentExempt)} ` +
        'and no fundable stake account owned by the bond account. ' +
        'There is nothing to refund.',
    )
  }

  if (bondOwnedStakes.length > 0) {
    logger.info(
      `Funding ${bondOwnedStakes.length} stake account(s) owned by bond account ` +
        `${bondAccount.toBase58()} to the bond: [` +
        `${bondOwnedStakes.map(s => s.publicKey.toBase58()).join(',')}]`,
    )
  }

  let refundIx: TransactionInstruction | undefined
  if (excessLamports > 0) {
    recordAmountLamports(excessLamports.toString())
    if (stakeAccount === undefined) {
      const bondFunded = (
        await findBondNonSettlementStakeAccounts({
          program,
          configAccount: config,
          bondAccount,
          voteAccount,
        })
      ).filter(isActivatingOrActive)
      const candidates = bondFunded.length > 0 ? bondFunded : bondOwnedStakes
      const smallest = candidates
        .sort((a, b) => a.account.lamports - b.account.lamports)
        .at(0)
      if (smallest === undefined) {
        throw new Error(
          `No bond-funded stake account found for bond ${bondAccount.toBase58()}. ` +
            "Fund the bond first with 'fund-bond-sol', then re-run this command.",
        )
      }
      stakeAccount = smallest.publicKey
    }
    ;({ instruction: refundIx } = await refundBondBalanceInstruction({
      program,
      bondAccount,
      configAccount: config,
      voteAccount,
      stakeAccount,
    }))
    logger.info(
      `Refunding the balance above rent (currently ${formatToSol(excessLamports)}) ` +
        `from bond account ${bondAccount.toBase58()} ` +
        `of vote account ${voteAccount.toBase58()} to stake account ${stakeAccount.toBase58()}`,
    )
  } else if (stakeAccount !== undefined) {
    logger.warn(
      `Bond account ${bondAccount.toBase58()} has no lamports above rent to refund, ` +
        `--stake-account ${stakeAccount.toBase58()} is not used`,
    )
  }

  // split txs simulate chunk by chunk: the refund target's funding must share its chunk
  const targetIndex = bondOwnedStakes.findIndex(
    s => stakeAccount?.equals(s.publicKey) === true,
  )
  if (targetIndex > 0) {
    bondOwnedStakes.unshift(...bondOwnedStakes.splice(targetIndex, 1))
  }
  const fundIxs: TransactionInstruction[] = []
  for (const stake of bondOwnedStakes) {
    const { instruction } = await fundBondSelfOwnedInstruction({
      program,
      bondAccount,
      configAccount: config,
      voteAccount,
      stakeAccount: stake.publicKey,
    })
    fundIxs.push(instruction)
  }
  const leading = targetIndex >= 0 ? 1 : 0
  tx.add(
    ...fundIxs.slice(0, leading),
    ...(refundIx === undefined ? [] : [refundIx]),
    ...fundIxs.slice(leading),
  )
  recordResolvedAccounts({
    bondAccount,
    voteAccount,
    configAccount: config,
    stakeAccount,
  })

  await splitAndExecuteTxHandleErrors({
    connection: provider.connection,
    transaction: tx,
    errMessage: `Failed to refund bond account ${bondAccount.toBase58()}`,
    signers,
    logger,
    computeUnitLimit:
      computeUnitLimit ??
      Math.min(
        1_400_000,
        (excessLamports > 0 ? REFUND_BOND_BALANCE_LIMIT_UNITS : 0) +
          bondOwnedStakes.length * FUND_BOND_SELF_OWNED_LIMIT_UNITS,
      ),
    computeUnitPrice,
    simulate,
    printOnly,
    confirmOpts: confirmationFinality,
    confirmWaitTime,
    sendOpts: { skipPreflight },
  })
  if (bondOwnedStakes.length > 0) {
    logger.info(
      txOutcomeMessage(
        simulate || printOnly,
        `${bondOwnedStakes.length} stake account(s) owned by bond account ` +
          `${bondAccount.toBase58()} successfully funded to the bond`,
      ),
    )
  }
  if (stakeAccount !== undefined && excessLamports > 0) {
    logger.info(
      txOutcomeMessage(
        simulate || printOnly,
        `Bond account ${bondAccount.toBase58()} balance above rent ` +
          `successfully refunded to stake account ${stakeAccount.toBase58()}`,
      ),
    )
  }
}
