import { executeTxSimple, transaction } from '@marinade.finance/web3js-1x'
import { LAMPORTS_PER_SOL } from '@solana/web3.js'

import {
  FUND_BOND_EVENT,
  assertEvent,
  bondsWithdrawerAuthority,
  findBondNonSettlementStakeAccounts,
  fundBondSelfOwnedInstruction,
  getBondsFunding,
  getStakeAccount,
  parseCpiEvents,
} from '../../src'
import {
  createDelegatedStakeAccount,
  createVoteAccount,
  retryOnEpochRewardsPeriod,
} from '../utils/staking'
import {
  executeInitBondInstruction,
  executeInitConfigInstruction,
} from '../utils/testTransactions'
import { initTest } from '../utils/testValidator'

import type { ValidatorBondsProgram } from '../../src'
import type { AnchorExtendedProvider } from '@marinade.finance/anchor-common'
import type { PublicKey } from '@solana/web3.js'

describe('Validator Bonds fund bond self owned stake account', () => {
  let provider: AnchorExtendedProvider
  let program: ValidatorBondsProgram
  let configAccount: PublicKey
  let bondAccount: PublicKey
  let voteAccount: PublicKey

  beforeAll(() => {
    ;({ provider, program } = initTest())
  })

  beforeEach(async () => {
    ;({ configAccount } = await executeInitConfigInstruction({
      program,
      provider,
    }))
    const { voteAccount: validatorVoteAccount, validatorIdentity } =
      await createVoteAccount({ provider })
    voteAccount = validatorVoteAccount
    ;({ bondAccount } = await executeInitBondInstruction({
      program,
      provider,
      configAccount,
      voteAccount,
      validatorIdentity,
    }))
  })

  it('bond-owned stake account counts as bond funding once funded', async () => {
    const lamports = 2 * LAMPORTS_PER_SOL
    const stakeAccount = await createDelegatedStakeAccount({
      provider,
      lamports,
      voteAccount,
      withdrawer: bondAccount,
      staker: bondAccount,
    })
    expect((await getStakeAccount(provider, stakeAccount)).withdrawer).toEqual(
      bondAccount,
    )
    expect(
      await findBondNonSettlementStakeAccounts({
        program,
        configAccount,
        bondAccount,
      }),
    ).toEqual([])
    const [fundingBefore] = await getBondsFunding({
      program,
      configAccount,
      bondAccounts: [bondAccount],
    })
    expect(fundingBefore?.amountFundedAtBond.toNumber()).toEqual(0)
    expect(fundingBefore?.numberActiveStakeAccounts).toEqual(0)

    const tx = await transaction(provider)
    const { instruction } = await fundBondSelfOwnedInstruction({
      program,
      bondAccount,
      configAccount,
      stakeAccount,
    })
    tx.add(instruction)
    const executionReturn = await retryOnEpochRewardsPeriod(() =>
      executeTxSimple(provider.connection, tx, [provider.wallet]),
    )

    const [bondWithdrawer] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const stakeAccountData = await getStakeAccount(provider, stakeAccount)
    expect(stakeAccountData.staker).toEqual(bondWithdrawer)
    expect(stakeAccountData.withdrawer).toEqual(bondWithdrawer)

    const events = parseCpiEvents(program, executionReturn?.response)
    const e = assertEvent(events, FUND_BOND_EVENT)
    expect(e.bond).toEqual(bondAccount)
    expect(e.voteAccount).toEqual(voteAccount)
    expect(e.stakeAccount).toEqual(stakeAccount)
    expect(e.stakeAuthoritySigner).toEqual(bondAccount)
    expect(e.depositedAmount).toEqual(
      stakeAccountData.balanceLamports?.toNumber(),
    )

    const bondStakes = await findBondNonSettlementStakeAccounts({
      program,
      configAccount,
      bondAccount,
    })
    expect(bondStakes.map(s => s.publicKey)).toEqual([stakeAccount])
    const [funding] = await getBondsFunding({
      program,
      configAccount,
      bondAccounts: [bondAccount],
    })
    expect(funding?.amountFundedAtBond.toNumber()).toEqual(
      stakeAccountData.balanceLamports?.toNumber(),
    )
    expect(funding?.numberActiveStakeAccounts).toEqual(1)
  })
})
