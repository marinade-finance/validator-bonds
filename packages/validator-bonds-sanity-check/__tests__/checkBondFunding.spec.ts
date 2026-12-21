import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'fs'
import { tmpdir } from 'os'
import { join } from 'path'

import { CLIContext } from '@marinade.finance/cli-common'
import { NULL_LOG, setContext } from '@marinade.finance/ts-common'
import Decimal from 'decimal.js'

import {
  buildSlackBlocks,
  manageCheckBondFunding,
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

type Block = { type: string; text?: { type: string; text: string } }

function blocks(raw: unknown[]): Block[] {
  return buildSlackBlocks(select(raw)) as Block[]
}

const QUICKNODE = '5s3vajJvaAbabQvxFdiMfg14y23b2jvK6K2Mw4PYcYK'

describe('buildSlackBlocks', () => {
  it('puts the count and both epochs into the header', () => {
    const [header] = blocks([
      rawScore('A', 1115, 0, 5000),
      rawScore('A', 1116, 0, 5000),
      rawScore('B', 1116, 0, 3000),
    ])
    expect(header?.type).toBe('header')
    expect(header?.text?.text).toBe(
      'Unfunded bonds with Marinade stake (2) - epoch 1115 → 1116',
    )
  })

  it('puts only the current epoch into the header without a previous one', () => {
    const [header] = blocks([rawScore('A', 1116, 0, 5000)])
    expect(header?.text?.text).toBe(
      'Unfunded bonds with Marinade stake (1) - epoch 1116',
    )
  })

  it('states the thresholds and compares totals over the same validators', () => {
    const [, summary] = blocks([
      rawScore('A', 1115, 0, 6000),
      rawScore('A', 1116, 0, 5000),
      rawScore('B', 1116, 0, 3000),
    ])
    expect(summary?.text?.text).toBe(
      '*Report only.* Bond < 5 SOL and Marinade stake ≥ 1000 SOL. Total stake: 6,000 → 5,000 SOL, plus 3,000 SOL on 1 new.',
    )
  })

  it('omits the new part when every validator has previous values', () => {
    const [, summary] = blocks([
      rawScore('A', 1115, 0, 6000),
      rawScore('A', 1116, 0, 5000),
    ])
    expect(summary?.text?.text).toContain('Total stake: 6,000 → 5,000 SOL.')
  })

  it('states a single total when every validator is new', () => {
    const [, summary] = blocks([
      rawScore('C', 1115, 0, 5000),
      rawScore('A', 1116, 0, 5000),
      rawScore('B', 1116, 0, 3000),
    ])
    expect(summary?.text?.text).toContain('Total stake: 8,000 SOL, all new.')
  })

  it('states only the total when the input holds a single epoch', () => {
    const [, summary] = blocks([
      rawScore('A', 1116, 0, 5000),
      rawScore('B', 1116, 0, 3000),
    ])
    expect(summary?.text?.text).toContain('Total stake: 8,000 SOL.')
  })

  it('shows only current values when the input holds a single epoch', () => {
    const [, , rows] = blocks([rawScore('A', 1116, 0, 5000)])
    expect(rows?.text?.text).toBe(
      '```A\n  stake 5,000 (liquid 5,000, native 0) | bond 0.00```',
    )
  })

  it('rounds the bond down so a value below the threshold never shows it', () => {
    const [, , rows] = blocks([rawScore('A', 1116, 4.996, 5000)])
    expect(rows?.text?.text).toContain('| bond 4.99')
  })

  it('caps the rows and states how many are left out', () => {
    const raw = Array.from({ length: 201 }, (_, i) =>
      rawScore(`V${String(i).padStart(3, '0')}`, 1116, 0, 1_000_000 - i),
    )
    const all = blocks(raw)
    const rowSections = all.slice(2, -1)
    expect(rowSections).toHaveLength(25)
    expect(rowSections[24]?.text?.text).toContain('V199')
    expect(rowSections[24]?.text?.text).not.toContain('V200')
    expect(all.at(-1)?.text?.text).toBe(
      '… and 1 more, see the unfunded-bonds-report.json artifact',
    )
    expect(all.length).toBeLessThan(50)
  })

  it('shows previous and current stake split and bond for a validator', () => {
    const [, , rows] = blocks([
      rawScore(QUICKNODE, 1115, 0.5, 174056.13, 170000.4),
      rawScore(QUICKNODE, 1116, 0, 173930.24, 169900.2),
    ])
    expect(rows?.type).toBe('section')
    expect(rows?.text?.text).toBe(
      '```' +
        QUICKNODE +
        '\n  stake 174,056 → 173,930 (liquid 170,000 → 169,900, native 4,056 → 4,030) | bond 0.50 → 0.00```',
    )
  })

  it('marks a validator without previous values as new', () => {
    const [, , rows] = blocks([
      rawScore('B', 1115, 0, 5000),
      rawScore('A', 1116, 0, 5000),
    ])
    expect(rows?.text?.text).toBe(
      '```A\n  stake new → 5,000 (liquid new → 5,000, native new → 0) | bond new → 0.00```',
    )
  })

  it('shows a missing bond as none', () => {
    const [, , rows] = blocks([
      rawScore('A', 1115, null, 5000),
      rawScore('A', 1116, null, 5000),
    ])
    expect(rows?.text?.text).toContain('| bond none → none')
  })

  it('splits rows into sections that fit the Slack text limit', () => {
    const raw = Array.from({ length: 30 }, (_, i) =>
      rawScore(
        QUICKNODE.slice(0, 42) + String(i).padStart(2, '0'),
        1116,
        0,
        9_999_999 - i,
      ),
    )
    raw.push(...raw.map(r => ({ ...r, epoch: 1115, scoringRunId: 1115 })))
    const rowSections = blocks(raw).slice(2)
    expect(rowSections).toHaveLength(4)
    for (const section of rowSections) {
      expect(section.text?.text.length).toBeLessThanOrEqual(3000)
    }
  })

  it('returns no blocks for an empty report', () => {
    expect(blocks([rawScore('A', 1116, 100, 5000)])).toEqual([])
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

describe('manageCheckBondFunding', () => {
  let dir: string

  beforeEach(() => {
    dir = mkdtempSync(join(tmpdir(), 'bond-funding-'))
  })

  afterEach(() => {
    rmSync(dir, { recursive: true, force: true })
  })

  function run(raw: unknown, bondThresholdSol = BOND_THRESHOLD): string {
    const samScores = join(dir, 'sam-scores.json')
    const output = join(dir, 'report.json')
    writeFileSync(samScores, JSON.stringify(raw))
    manageCheckBondFunding({
      samScores,
      output,
      bondThresholdSol,
      minStakeSol: MIN_STAKE,
    })
    return output
  }

  it('writes the report with numbers and the Slack payload parts', () => {
    const output = run([
      rawScore('A', 1115, 1, 6000, 5000),
      rawScore('A', 1116, null, 5000, 4000),
    ])
    const report = JSON.parse(readFileSync(output, 'utf-8'))
    expect(report).toEqual({
      epoch: 1116,
      previousEpoch: 1115,
      bondThresholdSol: 5,
      minStakeSol: 1000,
      validators: [
        {
          voteAccount: 'A',
          current: {
            bondBalanceSol: null,
            marinadeActivatedStakeSol: 5000,
            marinadeLiquidStakeSol: 4000,
            marinadeNativeStakeSol: 1000,
          },
          previous: {
            bondBalanceSol: 1,
            marinadeActivatedStakeSol: 6000,
            marinadeLiquidStakeSol: 5000,
            marinadeNativeStakeSol: 1000,
          },
        },
      ],
      slackText: 'Unfunded bonds with Marinade stake: 1 validators, epoch 1116',
      slackBlocks: expect.any(Array),
    })
    expect(report.slackBlocks).toHaveLength(3)
  })

  it('rejects a missing input file', () => {
    expect(() =>
      manageCheckBondFunding({
        samScores: join(dir, 'missing.json'),
        output: join(dir, 'report.json'),
        bondThresholdSol: BOND_THRESHOLD,
        minStakeSol: MIN_STAKE,
      }),
    ).toThrow('Failed to read SAM scores')
  })

  it('rejects a negative threshold', () => {
    expect(() => run([rawScore('A', 1116, 0, 5000)], new Decimal(-1))).toThrow(
      'Thresholds must be finite and not negative',
    )
  })

  it.each([NaN, Infinity])('rejects a %s threshold', value => {
    expect(() =>
      run([rawScore('A', 1116, 0, 5000)], new Decimal(value)),
    ).toThrow('Thresholds must be finite and not negative')
  })
})
