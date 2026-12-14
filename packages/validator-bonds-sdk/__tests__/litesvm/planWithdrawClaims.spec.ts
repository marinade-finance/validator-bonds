import BN from 'bn.js'

import { planWithdrawClaims } from '../../src/orchestrators/orchestrateWithdrawRequest'
import { minimalSizeStakeAccount } from '../../src/web3.js'

const SOL = new BN(1_000_000_000)
const MINIMAL_SIZE = minimalSizeStakeAccount(SOL)

function sol(amount: number): BN {
  return new BN(amount * 1_000).mul(SOL).divn(1_000)
}

// the checks of claim_withdraw_request, applied to the claims in emitted order
function replayClaims(
  groupLamports: BN[],
  amountToWithdraw: BN,
  plan: { whole: number[]; split?: number },
): BN {
  let remaining = amountToWithdraw
  const claimed =
    plan.split === undefined ? plan.whole : [...plan.whole, plan.split]
  for (const index of claimed) {
    const lamports = groupLamports[index]
    if (lamports === undefined) {
      throw new Error(`no group ${index}`)
    }
    if (!remaining.gtn(0)) {
      throw new Error('WithdrawRequestAlreadyFulfilled')
    }
    if (lamports.gt(remaining)) {
      if (lamports.sub(remaining).lt(MINIMAL_SIZE)) {
        throw new Error('StakeAccountNotBigEnoughToSplit')
      }
      if (remaining.lt(MINIMAL_SIZE)) {
        throw new Error('WithdrawRequestAmountTooSmall')
      }
      remaining = new BN(0)
    } else {
      remaining = remaining.sub(lamports)
    }
  }
  return amountToWithdraw.sub(remaining)
}

function expectValidPlan(
  groupLamports: BN[],
  amountToWithdraw: BN,
): ReturnType<typeof planWithdrawClaims> {
  const plan = planWithdrawClaims(groupLamports, amountToWithdraw, MINIMAL_SIZE)
  expect(
    replayClaims(groupLamports, amountToWithdraw, plan).toString(),
  ).toEqual(plan.withdrawn.toString())
  return plan
}

function summary(plan: ReturnType<typeof planWithdrawClaims>) {
  return { ...plan, withdrawn: plan.withdrawn.toString() }
}

describe('Plan withdraw request claims over merge groups', () => {
  it('stops claiming once a smaller group covers the request', () => {
    // active 5 + 5.5 merged, inactive 10
    const plan = expectValidPlan([sol(10.5), sol(10)], sol(10))
    expect(summary(plan)).toEqual({ whole: [1], withdrawn: sol(10).toString() })
  })

  it('does not claim a group after earlier groups cover the request exactly', () => {
    // active 2 + 3.5 merged, inactive 3, activating 5
    const plan = expectValidPlan([sol(5.5), sol(3), sol(5)], sol(8))
    expect(plan.withdrawn.toString()).toEqual(sol(8).toString())
    expect(plan.whole.length + (plan.split === undefined ? 0 : 1)).toEqual(2)
  })

  it('never splits off a leftover below the minimal size', () => {
    // active 5, inactive 5.5, activating 6
    const plan = expectValidPlan([sol(5), sol(5.5), sol(6)], sol(10))
    expect(plan.withdrawn.toString()).toEqual(sol(10).toString())
    expect(plan.split).toBeDefined()
  })

  it('splits no group for a remainder below the minimal size', () => {
    const plan = expectValidPlan([sol(9.5), sol(12)], sol(10))
    expect(summary(plan)).toEqual({
      whole: [],
      split: 1,
      withdrawn: sol(10).toString(),
    })
  })

  it('claims what it can when no plan covers the request', () => {
    const plan = expectValidPlan([sol(5), sol(6)], sol(10))
    expect(summary(plan)).toEqual({ whole: [1], withdrawn: sol(6).toString() })
  })

  it('claims a whole group that leaves a remainder below the minimal size', () => {
    const plan = expectValidPlan([sol(79)], sol(80))
    expect(summary(plan)).toEqual({ whole: [0], withdrawn: sol(79).toString() })
  })

  it('claims nothing when there is nothing to withdraw', () => {
    const plan = expectValidPlan([sol(5)], new BN(0))
    expect(summary(plan)).toEqual({
      whole: [],
      withdrawn: new BN(0).toString(),
    })
  })

  it('refuses to plan over too many groups', () => {
    expect(() =>
      planWithdrawClaims(Array(17).fill(sol(2)) as BN[], sol(10), MINIMAL_SIZE),
    ).toThrow('17 stake account groups')
  })
})
