import { Keypair, StakeProgram } from '@solana/web3.js'
import BN from 'bn.js'

import { calculateFundableAmount } from '../../src'

import type { StakeAccountParsed } from '../../src'
import type { ProgramAccountInfo } from '@marinade.finance/web3js-1x'

const RENT = 2_282_880
const MIN_STAKE = new BN(1_000_000_000)
const FLOOR = RENT + MIN_STAKE.toNumber()

function stakeAccount(
  lamports: number,
  rentExemptReserve: number | null = RENT,
): ProgramAccountInfo<StakeAccountParsed> {
  const address = Keypair.generate().publicKey
  return {
    publicKey: address,
    account: {
      executable: false,
      owner: StakeProgram.programId,
      lamports,
      rentEpoch: 0,
      data: {
        address,
        withdrawer: null,
        staker: null,
        voter: null,
        activationEpoch: null,
        deactivationEpoch: null,
        isCoolingDown: false,
        isLockedUp: false,
        balanceLamports: new BN(lamports),
        stakedLamports: null,
        rentExemptReserve:
          rentExemptReserve === null ? null : new BN(rentExemptReserve),
        currentEpoch: 0,
        currentTimestamp: 0,
      },
    },
  }
}

describe('calculateFundableAmount', () => {
  it('two accounts at exactly the floor fund nothing', () => {
    expect(
      calculateFundableAmount(
        [stakeAccount(FLOOR), stakeAccount(FLOOR)],
        MIN_STAKE,
      ).toNumber(),
    ).toEqual(0)
  })

  it('counts the lamports above the floor', () => {
    expect(
      calculateFundableAmount([stakeAccount(FLOOR + 5)], MIN_STAKE).toNumber(),
    ).toEqual(5)
  })

  it('an account below the floor contributes zero', () => {
    expect(
      calculateFundableAmount(
        [stakeAccount(FLOOR - 1), stakeAccount(FLOOR + 3)],
        MIN_STAKE,
      ).toNumber(),
    ).toEqual(3)
  })

  it('an account without a stored reserve contributes zero', () => {
    expect(
      calculateFundableAmount(
        [stakeAccount(10 * FLOOR, null)],
        MIN_STAKE,
      ).toNumber(),
    ).toEqual(0)
  })

  it('uses each account its own stored reserve', () => {
    expect(
      calculateFundableAmount(
        [stakeAccount(FLOOR + 10, RENT + 4), stakeAccount(FLOOR + 10, RENT)],
        MIN_STAKE,
      ).toNumber(),
    ).toEqual(6 + 10)
  })

  it('sums over every account', () => {
    expect(
      calculateFundableAmount(
        [
          stakeAccount(FLOOR + 1),
          stakeAccount(FLOOR + 20),
          stakeAccount(FLOOR + 300),
        ],
        MIN_STAKE,
      ).toNumber(),
    ).toEqual(321)
  })
})
