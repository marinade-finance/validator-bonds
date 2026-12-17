import { CliCommandError } from '@marinade.finance/cli-common'
import Decimal from 'decimal.js'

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
