import { readFileSync, writeFileSync } from 'fs'

import { CliCommandError } from '@marinade.finance/cli-common'
import { getContext } from '@marinade.finance/ts-common'
import {
  Connection,
  LAMPORTS_PER_SOL,
  PublicKey,
  StakeProgram,
} from '@solana/web3.js'
import Decimal from 'decimal.js'
import YAML from 'yaml'

import type { Command } from 'commander'

export function installCheckBondFunding(program: Command) {
  program
    .command('check-bond-funding')
    .description(
      'Report validators holding Marinade stake while their bond is below a threshold, ' +
        'comparing the latest SAM auction with the previous one',
    )
    .requiredOption(
      '--sam-scores <path>',
      'Path to SAM scores JSON of the last two auctions (scoring API /api/v1/scores/sam?lastEpochs=2)',
    )
    .requiredOption('--output <path>', 'Path to write the report JSON to')
    .option(
      '--bond-threshold-sol <sol>',
      'A bond balance below this value counts as unfunded; a missing bond always does',
      d => new Decimal(d),
      new Decimal(5),
    )
    .option(
      '--min-stake-sol <sol>',
      'Minimum Marinade stake (liquid and native) for a validator to be reported',
      d => new Decimal(d),
      new Decimal(1000),
    )
    .option(
      '--rpc-url <url>',
      'RPC to read the deactivating stake from; the report has no such data without it',
    )
    .option(
      '--settlement-config <path>',
      'Path to settlement-config.yaml, its whitelist_stake_authorities mark the Marinade stake on-chain',
      './settlement-config.yaml',
    )
    .action(manageCheckBondFunding)
}

export type SamScore = {
  voteAccount: string
  epoch: number
  scoringRunId: number
  bondBalanceSol: Decimal | null
  marinadeActivatedStakeSol: Decimal
  marinadeLiquidStakeSol: Decimal
}

export type FundingValues = {
  bondBalanceSol: Decimal | null
  marinadeActivatedStakeSol: Decimal
  marinadeLiquidStakeSol: Decimal
  marinadeNativeStakeSol: Decimal
}

export type OnChainStake = {
  deactivatingSol: Decimal
  remainingSol: Decimal
}

export type UnfundedBond = {
  voteAccount: string
  current: FundingValues
  previous: FundingValues | null
  onChain?: OnChainStake
}

export type BondFundingReport = {
  epoch: number
  previousEpoch: number | null
  bondThresholdSol: Decimal
  minStakeSol: Decimal
  validators: UnfundedBond[]
}

function invalidRecord(index: number, reason: string): CliCommandError {
  return CliCommandError.instance(
    `Invalid SAM score record at index ${index}: ${reason}`,
  )
}

export function parseSamScores(raw: unknown): SamScore[] {
  if (!Array.isArray(raw) || raw.length === 0) {
    throw CliCommandError.instance('SAM scores must be a non-empty JSON array')
  }
  return raw.map((record: unknown, index) => {
    const r = record as Record<string, unknown> | null
    const values = r?.values as Record<string, unknown> | undefined
    if (typeof r?.voteAccount !== 'string') {
      throw invalidRecord(index, 'voteAccount is not a string')
    }
    if (typeof r.epoch !== 'number' || typeof r.scoringRunId !== 'number') {
      throw invalidRecord(index, 'epoch or scoringRunId is not a number')
    }
    if (
      typeof values?.marinadeActivatedStakeSol !== 'number' ||
      typeof values.marinadeLiquidStakeSol !== 'number'
    ) {
      throw invalidRecord(index, 'Marinade stake values are not numbers')
    }
    if (
      values.bondBalanceSol !== null &&
      typeof values.bondBalanceSol !== 'number'
    ) {
      throw invalidRecord(index, 'bondBalanceSol is neither number nor null')
    }
    return {
      voteAccount: r.voteAccount,
      epoch: r.epoch,
      scoringRunId: r.scoringRunId,
      bondBalanceSol:
        values.bondBalanceSol === null
          ? null
          : new Decimal(values.bondBalanceSol),
      marinadeActivatedStakeSol: new Decimal(values.marinadeActivatedStakeSol),
      marinadeLiquidStakeSol: new Decimal(values.marinadeLiquidStakeSol),
    }
  })
}

function latestRun(scores: SamScore[], epoch: number): Map<string, SamScore> {
  const ofEpoch = scores.filter(s => s.epoch === epoch)
  const runId = Math.max(...ofEpoch.map(s => s.scoringRunId))
  return new Map(
    ofEpoch.filter(s => s.scoringRunId === runId).map(s => [s.voteAccount, s]),
  )
}

function fundingValues(score: SamScore): FundingValues {
  return {
    bondBalanceSol: score.bondBalanceSol,
    marinadeActivatedStakeSol: score.marinadeActivatedStakeSol,
    marinadeLiquidStakeSol: score.marinadeLiquidStakeSol,
    marinadeNativeStakeSol: score.marinadeActivatedStakeSol.minus(
      score.marinadeLiquidStakeSol,
    ),
  }
}

export function selectUnfundedBonds(
  scores: SamScore[],
  bondThresholdSol: Decimal,
  minStakeSol: Decimal,
): BondFundingReport {
  const epochs = [...new Set(scores.map(s => s.epoch))].sort((a, b) => b - a)
  const epoch = epochs[0]
  if (epoch === undefined) {
    throw CliCommandError.instance('No SAM scores to check')
  }
  const previousEpoch = epochs[1] ?? null
  const previous =
    previousEpoch === null
      ? new Map<string, SamScore>()
      : latestRun(scores, previousEpoch)

  const validators = [...latestRun(scores, epoch).values()]
    .filter(
      s =>
        (s.bondBalanceSol === null || s.bondBalanceSol.lt(bondThresholdSol)) &&
        s.marinadeActivatedStakeSol.gte(minStakeSol),
    )
    .sort(
      (a, b) =>
        b.marinadeActivatedStakeSol.cmp(a.marinadeActivatedStakeSol) ||
        (a.voteAccount < b.voteAccount ? -1 : 1),
    )
    .map(s => {
      const prev = previous.get(s.voteAccount)
      return {
        voteAccount: s.voteAccount,
        current: fundingValues(s),
        previous: prev ? fundingValues(prev) : null,
      }
    })

  return { epoch, previousEpoch, bondThresholdSol, minStakeSol, validators }
}

const STAKER_OFFSET = 12
const VOTER_OFFSET = 124
const ACTIVATION_EPOCH_OFFSET = 164
const DEACTIVATION_EPOCH_OFFSET = 172
const STAKE_OFFSET = 156
const DELEGATION_END = 180
const U64_MAX = 2n ** 64n - 1n

export function sumOnChainStake(
  stakeAccounts: Buffer[],
  stakeAuthorities: Set<string>,
  epoch: number,
): OnChainStake {
  let deactivating = 0n
  let remaining = 0n
  for (const data of stakeAccounts) {
    const staker = new PublicKey(
      data.subarray(STAKER_OFFSET, STAKER_OFFSET + 32),
    ).toBase58()
    if (!stakeAuthorities.has(staker)) {
      continue
    }
    const stake = data.readBigUInt64LE(STAKE_OFFSET)
    const activationEpoch = data.readBigUInt64LE(ACTIVATION_EPOCH_OFFSET)
    const deactivationEpoch = data.readBigUInt64LE(DEACTIVATION_EPOCH_OFFSET)
    if (deactivationEpoch === U64_MAX) {
      remaining += stake
    } else if (
      deactivationEpoch >= BigInt(epoch) &&
      deactivationEpoch !== activationEpoch
    ) {
      deactivating += stake
    }
  }
  const toSol = (lamports: bigint) =>
    new Decimal(lamports.toString()).div(LAMPORTS_PER_SOL)
  return {
    deactivatingSol: toSol(deactivating),
    remainingSol: toSol(remaining),
  }
}

export function parseStakeAuthorities(settlementConfig: string): Set<string> {
  const config = YAML.parse(settlementConfig) as {
    whitelist_stake_authorities?: unknown
  } | null
  const authorities = config?.whitelist_stake_authorities
  if (!Array.isArray(authorities) || authorities.length === 0) {
    throw CliCommandError.instance(
      'Settlement config has no whitelist_stake_authorities',
    )
  }
  return new Set(authorities.map(a => new PublicKey(a as string).toBase58()))
}

async function loadOnChainStake(
  validators: UnfundedBond[],
  rpcUrl: string,
  stakeAuthorities: Set<string>,
): Promise<UnfundedBond[]> {
  const connection = new Connection(rpcUrl, 'confirmed')
  const { epoch } = await connection.getEpochInfo()
  const result: UnfundedBond[] = []
  for (const validator of validators) {
    const accounts = await connection.getProgramAccounts(
      StakeProgram.programId,
      {
        dataSlice: { offset: 0, length: DELEGATION_END },
        filters: [
          { memcmp: { offset: VOTER_OFFSET, bytes: validator.voteAccount } },
        ],
      },
    )
    result.push({
      ...validator,
      onChain: sumOnChainStake(
        accounts.map(a => a.account.data),
        stakeAuthorities,
        epoch,
      ),
    })
  }
  return result
}

const ROWS_PER_SECTION = 8
const MAX_ROWS = 200

function formatStake(stake: Decimal): string {
  return stake.toDecimalPlaces(0).toNumber().toLocaleString('en-US')
}

function formatBond(bond: Decimal | null): string {
  return bond === null ? 'none' : bond.toFixed(2, Decimal.ROUND_DOWN)
}

function change<T>(
  previous: FundingValues | null,
  current: FundingValues,
  pick: (v: FundingValues) => T,
  format: (value: T) => string,
): string {
  const from = previous === null ? 'new' : format(pick(previous))
  return `${from} → ${format(pick(current))}`
}

function formatRow(
  { voteAccount, previous, current, onChain }: UnfundedBond,
  hasPreviousEpoch: boolean,
): string {
  const show = <T>(
    pick: (v: FundingValues) => T,
    format: (value: T) => string,
  ) =>
    hasPreviousEpoch
      ? change(previous, current, pick, format)
      : format(pick(current))
  const stake = (pick: (v: FundingValues) => Decimal) => show(pick, formatStake)
  return (
    `${voteAccount}\n` +
    `  stake ${stake(v => v.marinadeActivatedStakeSol)}` +
    ` (liquid ${stake(v => v.marinadeLiquidStakeSol)},` +
    ` native ${stake(v => v.marinadeNativeStakeSol)})` +
    ` | bond ${show(v => v.bondBalanceSol, formatBond)}` +
    (onChain?.deactivatingSol.gte(1)
      ? `\n  deactivating ${formatStake(onChain.deactivatingSol)}, remaining ${formatStake(onChain.remainingSol)}`
      : '')
  )
}

function formatOnChainSummary(validators: UnfundedBond[]): string | null {
  const known = validators.flatMap(v =>
    v.onChain ? [{ bond: v.current.bondBalanceSol, ...v.onChain }] : [],
  )
  if (known.length === 0) {
    return null
  }
  const remaining = (rows: typeof known) =>
    formatStake(Decimal.sum(0, ...rows.map(r => r.remainingSol)))
  const deactivating = formatStake(
    Decimal.sum(0, ...known.map(r => r.deactivatingSol)),
  )
  const withoutBond = known.filter(r => r.bond === null || r.bond.lte(0))
  return (
    `*Now deactivating ${deactivating} SOL. Still to go ${remaining(known)} SOL, ` +
    `of it ${remaining(withoutBond)} SOL with no bond left.*`
  )
}

function mrkdwnSection(text: string) {
  return { type: 'section', text: { type: 'mrkdwn', text } }
}

export function buildSlackBlocks(report: BondFundingReport): unknown[] {
  const { validators, epoch, previousEpoch } = report
  if (validators.length === 0) {
    return []
  }
  const epochs =
    previousEpoch === null ? `${epoch}` : `${previousEpoch} → ${epoch}`
  const sumStake = (values: FundingValues[]) =>
    formatStake(Decimal.sum(0, ...values.map(v => v.marinadeActivatedStakeSol)))
  const known = validators.flatMap(v =>
    v.previous ? [{ previous: v.previous, current: v.current }] : [],
  )
  const newCount = validators.length - known.length
  const newTotal = sumStake(
    validators.filter(v => v.previous === null).map(v => v.current),
  )
  const total =
    previousEpoch === null
      ? `${newTotal} SOL`
      : known.length === 0
        ? `${newTotal} SOL, all new`
        : `${sumStake(known.map(v => v.previous))} → ${sumStake(known.map(v => v.current))} SOL` +
          (newCount > 0 ? `, plus ${newTotal} SOL on ${newCount} new` : '')

  const shown = validators.slice(0, MAX_ROWS)
  const rowSections = []
  for (let i = 0; i < shown.length; i += ROWS_PER_SECTION) {
    const rows = shown
      .slice(i, i + ROWS_PER_SECTION)
      .map(v => formatRow(v, previousEpoch !== null))
    rowSections.push(mrkdwnSection('```' + rows.join('\n') + '```'))
  }
  if (validators.length > MAX_ROWS) {
    rowSections.push(
      mrkdwnSection(
        `… and ${validators.length - MAX_ROWS} more, see the unfunded-bonds-report.json artifact`,
      ),
    )
  }
  const onChainSummary = formatOnChainSummary(validators)
  if (onChainSummary !== null) {
    rowSections.push(mrkdwnSection(onChainSummary))
  }

  return [
    {
      type: 'header',
      text: {
        type: 'plain_text',
        text: `Unfunded bonds with Marinade stake (${validators.length}) - epoch ${epochs}`,
      },
    },
    mrkdwnSection(
      `*Report only.* Bond < ${report.bondThresholdSol.toString()} SOL and ` +
        `Marinade stake ≥ ${report.minStakeSol.toString()} SOL. Total stake: ${total}.`,
    ),
    ...rowSections,
  ]
}

function fundingValuesJson(values: FundingValues) {
  return {
    bondBalanceSol: values.bondBalanceSol?.toNumber() ?? null,
    marinadeActivatedStakeSol: values.marinadeActivatedStakeSol.toNumber(),
    marinadeLiquidStakeSol: values.marinadeLiquidStakeSol.toNumber(),
    marinadeNativeStakeSol: values.marinadeNativeStakeSol.toNumber(),
  }
}

export async function manageCheckBondFunding({
  samScores,
  output,
  bondThresholdSol,
  minStakeSol,
  rpcUrl,
  settlementConfig,
}: {
  samScores: string
  output: string
  bondThresholdSol: Decimal
  minStakeSol: Decimal
  rpcUrl?: string
  settlementConfig: string
}) {
  const { logger } = getContext()
  if (
    [bondThresholdSol, minStakeSol].some(t => !t.isFinite() || t.isNegative())
  ) {
    throw CliCommandError.instance(
      `Thresholds must be finite and not negative, got bond ${bondThresholdSol.toString()} and stake ${minStakeSol.toString()}`,
    )
  }

  let raw: unknown
  try {
    raw = JSON.parse(readFileSync(samScores, 'utf-8'))
  } catch (err) {
    throw CliCommandError.instance(
      `Failed to read SAM scores from ${samScores}`,
      err,
    )
  }
  const report = selectUnfundedBonds(
    parseSamScores(raw),
    bondThresholdSol,
    minStakeSol,
  )
  if (rpcUrl !== undefined) {
    report.validators = await loadOnChainStake(
      report.validators,
      rpcUrl,
      parseStakeAuthorities(readFileSync(settlementConfig, 'utf-8')),
    )
  }

  writeFileSync(
    output,
    JSON.stringify({
      epoch: report.epoch,
      previousEpoch: report.previousEpoch,
      bondThresholdSol: bondThresholdSol.toNumber(),
      minStakeSol: minStakeSol.toNumber(),
      validators: report.validators.map(v => ({
        voteAccount: v.voteAccount,
        current: fundingValuesJson(v.current),
        previous: v.previous && fundingValuesJson(v.previous),
        onChain: v.onChain && {
          deactivatingSol: v.onChain.deactivatingSol.toNumber(),
          remainingSol: v.onChain.remainingSol.toNumber(),
        },
      })),
      slackText: `Unfunded bonds with Marinade stake: ${report.validators.length} validators, epoch ${report.epoch}`,
      slackBlocks: buildSlackBlocks(report),
    }),
  )
  logger.info(
    `Epoch ${report.epoch} (previous ${report.previousEpoch ?? 'none'}): ` +
      `${report.validators.length} validators with Marinade stake >= ${minStakeSol.toString()} SOL ` +
      `and bond < ${bondThresholdSol.toString()} SOL, report written to ${output}`,
  )
}
