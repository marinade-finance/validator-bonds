import { readFileSync, writeFileSync } from 'fs'

import { CliCommandError } from '@marinade.finance/cli-common'
import { getContext } from '@marinade.finance/ts-common'
import Decimal from 'decimal.js'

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

export type UnfundedBond = {
  voteAccount: string
  current: FundingValues
  previous: FundingValues | null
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
  { voteAccount, previous, current }: UnfundedBond,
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
    ` | bond ${show(v => v.bondBalanceSol, formatBond)}`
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

export function manageCheckBondFunding({
  samScores,
  output,
  bondThresholdSol,
  minStakeSol,
}: {
  samScores: string
  output: string
  bondThresholdSol: Decimal
  minStakeSol: Decimal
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
