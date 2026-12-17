import { CLIContext } from '@marinade.finance/cli-common'
import { NULL_LOG, setContext } from '@marinade.finance/ts-common'
import Decimal from 'decimal.js'

import {
  parseSamScores,
  selectUnfundedBonds,
} from '../src/commands/checkBondFunding'

beforeAll(() => {
  setContext(new CLIContext({ logger: NULL_LOG, commandName: 'test' }))
})

const BOND_THRESHOLD = new Decimal(5)
const MIN_STAKE = new Decimal(1000)

function rawScore(
  voteAccount: string,
  epoch: number,
  bondBalanceSol: number | null,
  marinadeActivatedStakeSol: number,
  marinadeLiquidStakeSol = marinadeActivatedStakeSol,
  scoringRunId = epoch,
) {
  return {
    voteAccount,
    epoch,
    scoringRunId,
    values: {
      bondBalanceSol,
      marinadeActivatedStakeSol,
      marinadeLiquidStakeSol,
    },
  }
}

function select(raw: unknown[]) {
  return selectUnfundedBonds(parseSamScores(raw), BOND_THRESHOLD, MIN_STAKE)
}

function votes(raw: unknown[]) {
  return select(raw).validators.map(v => v.voteAccount)
}

describe('selectUnfundedBonds', () => {
  it('selects only records of the highest epoch', () => {
    const report = select([
      rawScore('A', 1115, 0, 5000),
      rawScore('B', 1116, 10, 5000),
    ])
    expect(report.epoch).toBe(1116)
    expect(report.validators).toEqual([])
  })

  it('does not select a bond exactly at the threshold', () => {
    expect(votes([rawScore('A', 1116, 5, 5000)])).toEqual([])
  })

  it('selects a bond just below the threshold', () => {
    expect(votes([rawScore('A', 1116, 4.999999999, 5000)])).toEqual(['A'])
  })

  it('selects stake exactly at the minimum', () => {
    expect(votes([rawScore('A', 1116, 0, 1000)])).toEqual(['A'])
  })

  it('does not select stake just below the minimum', () => {
    expect(votes([rawScore('A', 1116, 0, 999.999999999)])).toEqual([])
  })

  it('selects a validator with no bond and enough stake', () => {
    const report = select([rawScore('A', 1116, null, 2643)])
    expect(report.validators.map(v => v.voteAccount)).toEqual(['A'])
    expect(report.validators[0]?.current.bondBalanceSol).toBeNull()
  })

  it('does not select an empty bond with stake below the minimum', () => {
    expect(votes([rawScore('A', 1116, 0, 10)])).toEqual([])
  })

  it('sorts by stake descending and breaks ties by vote account', () => {
    expect(
      votes([
        rawScore('C', 1116, 0, 2000),
        rawScore('B', 1116, 0, 9000),
        rawScore('A', 1116, 0, 2000),
      ]),
    ).toEqual(['B', 'A', 'C'])
  })

  it('attaches the previous epoch values of the same vote account', () => {
    const report = select([
      rawScore('A', 1115, 1, 84801, 80000),
      rawScore('A', 1116, 0, 62891, 60000),
    ])
    expect(report.previousEpoch).toBe(1115)
    const previous = report.validators[0]?.previous
    expect(previous?.bondBalanceSol?.toString()).toBe('1')
    expect(previous?.marinadeActivatedStakeSol.toString()).toBe('84801')
    expect(previous?.marinadeNativeStakeSol.toString()).toBe('4801')
  })

  it('leaves previous empty for a vote account new in the latest epoch', () => {
    const report = select([
      rawScore('B', 1115, 0, 5000),
      rawScore('A', 1116, 0, 5000),
    ])
    expect(report.previousEpoch).toBe(1115)
    expect(report.validators[0]?.previous).toBeNull()
  })

  it('has no previous epoch when the input holds a single epoch', () => {
    const report = select([rawScore('A', 1116, 0, 5000)])
    expect(report.previousEpoch).toBeNull()
    expect(report.validators[0]?.previous).toBeNull()
  })

  it('uses only the highest scoring run of an epoch', () => {
    const report = select([
      rawScore('A', 1116, 0, 5000, 5000, 469),
      rawScore('A', 1116, 10, 5000, 5000, 470),
      rawScore('B', 1116, 0, 5000, 5000, 469),
    ])
    expect(report.validators).toEqual([])
  })

  it('computes native stake as activated minus liquid exactly', () => {
    const report = select([
      rawScore('A', 1116, 1.06, 36680.303641385, 32911.642591233),
    ])
    expect(
      report.validators[0]?.current.marinadeNativeStakeSol.toString(),
    ).toBe('3768.661050152')
  })

  it('keeps the epoch when nothing matches', () => {
    const report = select([rawScore('A', 1116, 100, 5000)])
    expect(report.epoch).toBe(1116)
    expect(report.validators).toEqual([])
  })
})

describe('parseSamScores', () => {
  it('rejects a non-array', () => {
    expect(() => parseSamScores({})).toThrow()
  })

  it('rejects an empty array', () => {
    expect(() => parseSamScores([])).toThrow()
  })

  it('rejects a record without a vote account', () => {
    const record = rawScore('A', 1116, 0, 5000)
    expect(() =>
      parseSamScores([{ ...record, voteAccount: undefined }]),
    ).toThrow()
  })

  it('rejects a string bond balance', () => {
    const record = rawScore('A', 1116, 0, 5000)
    expect(() =>
      parseSamScores([
        { ...record, values: { ...record.values, bondBalanceSol: '0' } },
      ]),
    ).toThrow()
  })
})
