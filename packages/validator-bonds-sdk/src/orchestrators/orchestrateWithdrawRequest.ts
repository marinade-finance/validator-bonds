import assert from 'assert'

import {
  getStakeActivatingAndDeactivating,
  getStakeHistory,
} from '@anza-xyz/solana-rpc-get-stake-activation'
import { logDebug, logWarn } from '@marinade.finance/ts-common'
import { SYSVAR_STAKE_HISTORY_PUBKEY } from '@solana/web3.js'
import BN from 'bn.js'

import { getBond, getConfig, getWithdrawRequest } from '../api'
import { claimWithdrawRequestInstruction } from '../instructions/claimWithdrawRequest'
import { mergeStakeInstruction } from '../instructions/mergeStake'
import {
  bondAddress,
  bondsWithdrawerAuthority,
  withdrawRequestAddress,
} from '../sdk'
import { anchorProgramWalletPubkey } from '../utils'
import { findStakeAccounts, minimalSizeStakeAccount } from '../web3.js'

import type { ValidatorBondsProgram, WithdrawRequest } from '../sdk'
import type { StakeAccountParsed } from '../web3.js'
import type { StakeHistoryEntry } from '@anza-xyz/solana-rpc-get-stake-activation'
import type { Wallet as WalletInterface } from '@coral-xyz/anchor/dist/cjs/provider'
import type { LoggerPlaceholder } from '@marinade.finance/ts-common'
import type { ProgramAccountInfo } from '@marinade.finance/web3js-1x'
import type {
  Keypair,
  PublicKey,
  Signer,
  TransactionInstruction,
} from '@solana/web3.js'

/**
 * Returning the instructions for withdrawing the deposit (on top of the withdraw request)
 * while trying to find right accounts when available and merge them together.
 */
export async function orchestrateWithdrawDeposit({
  program,
  withdrawRequestAccount,
  bondAccount,
  configAccount,
  voteAccount,
  withdrawer,
  authority,
  splitStakeRentPayer = anchorProgramWalletPubkey(program),
  logger,
}: {
  program: ValidatorBondsProgram
  withdrawRequestAccount?: PublicKey
  bondAccount?: PublicKey
  configAccount?: PublicKey
  voteAccount?: PublicKey
  withdrawer?: PublicKey
  authority?: PublicKey | Keypair | Signer | WalletInterface // signer
  splitStakeRentPayer?: PublicKey | Keypair | Signer | WalletInterface // signer
  logger?: LoggerPlaceholder
}): Promise<{
  instructions: TransactionInstruction[]
  withdrawRequestAccount: PublicKey
  splitStakeAccounts: Keypair[] // required signer
  withdrawStakeAccounts: PublicKey[]
  amountToWithdraw: BN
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
  if (bondAccount === undefined && withdrawRequestAccount === undefined) {
    throw new Error(
      'orchestrateWithdrawDeposit: bondAccount and withdrawRequestAccount not provided, ' +
        'at least one has to be provided',
    )
  } else if (
    bondAccount === undefined &&
    withdrawRequestAccount !== undefined
  ) {
    withdrawRequestData = await getWithdrawRequest(
      program,
      withdrawRequestAccount,
    )
    bondAccount = withdrawRequestData.bond
  } else if (
    bondAccount !== undefined &&
    withdrawRequestAccount === undefined
  ) {
    withdrawRequestAccount = withdrawRequestAddress(
      bondAccount,
      program.programId,
    )[0]
  }
  assert(
    withdrawRequestAccount !== undefined,
    'this should not happen; withdrawRequestAccount is undefined',
  )
  assert(
    bondAccount !== undefined,
    'this should not happen; bondAccount is undefined',
  )

  if (configAccount === undefined) {
    const bondData = await getBond(program, bondAccount)
    configAccount = bondData.config
  }

  withdrawRequestData =
    withdrawRequestData ??
    (await getWithdrawRequest(program, withdrawRequestAccount))
  voteAccount = voteAccount ?? withdrawRequestData.voteAccount

  let amountToWithdraw = withdrawRequestData.requestedAmount.sub(
    withdrawRequestData.withdrawnAmount,
  )
  amountToWithdraw = amountToWithdraw.lten(0) ? new BN(0) : amountToWithdraw

  // calculating what are the stake accounts we need to merge to easily withdraw the deposit
  const [bondWithdrawerAuthority] = bondsWithdrawerAuthority(
    configAccount,
    program.programId,
  )
  const currentEpoch = (await program.provider.connection.getEpochInfo()).epoch
  const stakeAccountsFunded = (
    await findStakeAccounts({
      connection: program,
      staker: bondWithdrawerAuthority,
      withdrawer: bondWithdrawerAuthority,
      voter: withdrawRequestData.voteAccount,
      currentEpoch,
    })
  ).sort((x, y) =>
    x.account.lamports > y.account.lamports
      ? 1
      : x.account.lamports < y.account.lamports
        ? -1
        : 0,
  )
  logDebug(
    logger,
    'Found stake accounts: ' +
      JSON.stringify(stakeAccountsFunded.map(s => s.publicKey.toBase58())),
  )
  const { minimumStakeLamports } = await getConfig(program, configAccount)
  // the split leftover of the withdrawn stake has to be at least the minimal stake size
  const amountToSelect = amountToWithdraw.add(
    minimalSizeStakeAccount(minimumStakeLamports),
  )
  const stakeAccountsToWithdraw = stakeAccountsFunded.reduce<{
    stakesAmount: BN
    accounts: ProgramAccountInfo<StakeAccountParsed>[]
  }>(
    (acc, accountInfo) => {
      if (
        acc.stakesAmount.lt(amountToSelect) &&
        !acc.stakesAmount.eq(amountToWithdraw)
      ) {
        acc.stakesAmount = acc.stakesAmount.add(
          new BN(accountInfo.account.lamports),
        )
        acc.accounts.push(accountInfo)
      }
      return acc
    },
    {
      stakesAmount: new BN(0),
      accounts: [] as ProgramAccountInfo<StakeAccountParsed>[],
    },
  )

  const instructions: TransactionInstruction[] = []
  const withdrawStakeAccounts: PublicKey[] = []
  const splitStakeAccounts: Keypair[] = []

  // each state group is merged into its largest account, merge_stake rejects a smaller destination
  const stateGroups = new Map<
    string,
    ProgramAccountInfo<StakeAccountParsed>[]
  >()
  const stakeHistory = getStakeHistory(
    await program.provider.connection.getParsedAccountInfo(
      SYSVAR_STAKE_HISTORY_PUBKEY,
    ),
  )
  for (const stakeAccount of stakeAccountsToWithdraw.accounts) {
    const stateKey = mergeStateKey(
      stakeAccount,
      BigInt(currentEpoch),
      stakeHistory,
    )
    const group = stateGroups.get(stateKey) ?? []
    group.push(stakeAccount)
    stateGroups.set(stateKey, group)
  }
  const groups = [...stateGroups.values()]
  const { whole, split, withdrawn } = planWithdrawClaims(
    groups.map(group =>
      group.reduce((sum, s) => sum.add(new BN(s.account.lamports)), new BN(0)),
    ),
    amountToWithdraw,
    minimalSizeStakeAccount(minimumStakeLamports),
  )
  if (withdrawn.lt(amountToWithdraw)) {
    logWarn(
      logger,
      `Stake accounts of the bond ${bondAccount.toBase58()} cover only ` +
        `${withdrawn.toString()} of ${amountToWithdraw.toString()} lamports to withdraw ` +
        'now, claim again after the stake accounts change state',
    )
  }
  const claimedGroups = (split === undefined ? whole : [...whole, split]).map(
    index => {
      const group = groups[index]
      assert(group !== undefined)
      return group
    },
  )

  for (const group of claimedGroups) {
    const destinationStakeAccount = group.reduce((largest, s) =>
      s.account.lamports > largest.account.lamports ? s : largest,
    )
    for (const sourceStakeAccount of group) {
      if (sourceStakeAccount === destinationStakeAccount) {
        continue
      }
      const mergeIx = await mergeStakeInstruction({
        program,
        configAccount,
        sourceStakeAccount: sourceStakeAccount.publicKey,
        destinationStakeAccount: destinationStakeAccount.publicKey,
      })
      logDebug(
        logger,
        `Merging stake account: ${sourceStakeAccount.publicKey.toBase58()} -> ` +
          `${destinationStakeAccount.publicKey.toBase58()}`,
      )
      instructions.push(mergeIx.instruction)
    }

    const withdrawRequest = await claimWithdrawRequestInstruction({
      program,
      configAccount,
      withdrawRequestAccount,
      bondAccount,
      stakeAccount: destinationStakeAccount.publicKey,
      authority,
      voteAccount: withdrawRequestData.voteAccount,
      splitStakeRentPayer,
      withdrawer,
    })
    withdrawStakeAccounts.push(destinationStakeAccount.publicKey)
    splitStakeAccounts.push(withdrawRequest.splitStakeAccount)
    instructions.push(withdrawRequest.instruction)
  }

  if (stakeAccountsFunded.length === 0 && amountToWithdraw.gtn(0)) {
    throw new Error(
      'Claim withdraw request failed: No stake accounts found for bond account ' +
        `(${bondAccount.toBase58()}) to process the withdrawal.`,
    )
  }

  return {
    instructions,
    withdrawRequestAccount,
    splitStakeAccounts, // needed to be signers of whole transaction
    withdrawStakeAccounts,
    amountToWithdraw,
    voteAccount,
    bondAccount,
  }
}

/**
 * Merge group key of a stake account; transient stake, which native merge rejects, gets its own.
 * @param epoch current epoch
 * @param stakeHistory entries of the stake history sysvar
 * @returns key shared by the stake accounts that can be merged together
 */
export function mergeStateKey(
  stakeAccount: ProgramAccountInfo<StakeAccountParsed>,
  epoch: bigint,
  stakeHistory: StakeHistoryEntry[],
): string {
  const { voter, stakedLamports, activationEpoch, deactivationEpoch } =
    stakeAccount.account.data
  if (
    voter === null ||
    stakedLamports === null ||
    activationEpoch === null ||
    deactivationEpoch === null
  ) {
    return 'initialized'
  }
  const { effective, activating, deactivating } =
    getStakeActivatingAndDeactivating(
      {
        voterPubkey: voter.toBytes(),
        stake: BigInt(stakedLamports.toString()),
        activationEpoch: BigInt(activationEpoch.toString()),
        deactivationEpoch: BigInt(deactivationEpoch.toString()),
      },
      epoch,
      stakeHistory,
    )
  if (activating > 0n || deactivating > 0n) {
    return stakeAccount.publicKey.toBase58()
  }
  return effective > 0n ? 'active' : 'inactive'
}

const MAX_PLANNED_GROUPS = 16

/**
 * Picks the merge groups to claim so that every claim passes claim_withdraw_request:
 * whole groups fit the remaining amount, one group split last keeps the minimal size on both sides.
 * @param groupLamports lamports of each merge group
 * @param minimalSize minimal size of a stake account
 * @returns indexes of the groups claimed whole, the group split last, and the lamports withdrawn
 * @throws when there are more groups than can be planned
 */
export function planWithdrawClaims(
  groupLamports: BN[],
  amountToWithdraw: BN,
  minimalSize: BN,
): { whole: number[]; split?: number; withdrawn: BN } {
  if (groupLamports.length > MAX_PLANNED_GROUPS) {
    throw new Error(
      `Claim withdraw request failed: ${groupLamports.length} stake account groups ` +
        `of different states (max ${MAX_PLANNED_GROUPS}), claim after they finish (de)activating.`,
    )
  }
  const claimCount = (plan: { whole: number[]; split?: number }) =>
    plan.whole.length + (plan.split === undefined ? 0 : 1)
  let best: { whole: number[]; split?: number; withdrawn: BN } = {
    whole: [],
    withdrawn: new BN(0),
  }
  for (let mask = 0; mask < 1 << groupLamports.length; mask++) {
    const whole = groupLamports.flatMap((_, i) => ((mask >> i) & 1 ? [i] : []))
    const sum = groupLamports.reduce(
      (acc, lamports, i) => (whole.includes(i) ? acc.add(lamports) : acc),
      new BN(0),
    )
    const remaining = amountToWithdraw.sub(sum)
    if (remaining.isNeg()) {
      continue
    }
    const split = remaining.lt(minimalSize)
      ? -1
      : groupLamports.findIndex(
          (lamports, i) =>
            !whole.includes(i) && lamports.sub(remaining).gte(minimalSize),
        )
    const plan =
      split === -1
        ? { whole, withdrawn: sum }
        : { whole, split, withdrawn: amountToWithdraw }
    if (
      plan.withdrawn.gt(best.withdrawn) ||
      (plan.withdrawn.eq(best.withdrawn) && claimCount(plan) < claimCount(best))
    ) {
      best = plan
    }
  }
  return best
}
