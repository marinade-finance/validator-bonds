import assert from 'assert'

import { verifyError } from '@marinade.finance/anchor-common'
import { U64_MAX } from '@marinade.finance/web3js-1x'
import { Keypair, LAMPORTS_PER_SOL, StakeProgram } from '@solana/web3.js'

import { currentEpoch, warpToNextEpoch } from './litesvm'
import { initLiteSvmTest } from './litesvm'
import {
  Errors,
  resetStakeInstruction,
  bondsWithdrawerAuthority,
  getConfig,
  getRentExemptStake,
  settlementStakerAuthority,
} from '../../src'
import {
  StakeStates,
  authorizeStakeAccount,
  createBondsFundedStakeAccount,
  createSettlementFundedDelegatedStake,
  createSettlementFundedInitializedStake,
  createVoteAccount,
  delegatedStakeAccount,
  getAndCheckStakeAccount,
  removeVoteAccount,
} from '../utils/staking'
import {
  executeInitBondInstruction,
  executeInitConfigInstruction,
  executeInitSettlement,
} from '../utils/testTransactions'

import type { LiteSvmProvider } from './litesvm'
import type { ValidatorBondsProgram } from '../../src'
import type { PublicKey } from '@solana/web3.js'

describe('Validator Bonds reset stake', () => {
  let provider: LiteSvmProvider
  let program: ValidatorBondsProgram
  let configAccount: PublicKey
  let operatorAuthority: Keypair
  let validatorIdentity: Keypair
  let authorizedWithdrawer: Keypair
  let voteAccount: PublicKey

  beforeAll(() => {
    ;({ provider, program } = initLiteSvmTest())
  })

  beforeEach(async () => {
    ;({ configAccount, operatorAuthority } = await executeInitConfigInstruction(
      {
        program,
        provider,
      },
    ))
    ;({ voteAccount, validatorIdentity, authorizedWithdrawer } =
      await createVoteAccount({
        provider,
      }))
    await executeInitBondInstruction({
      program,
      provider,
      configAccount,
      voteAccount,
      validatorIdentity,
    })
  })

  it('reset settlement stake account', async () => {
    const fakeSettlement = Keypair.generate().publicKey
    const stakeAccount = await createSettlementFundedDelegatedStake({
      program,
      provider,
      configAccount,
      settlementAccount: fakeSettlement,
      voteAccount,
      lamports: LAMPORTS_PER_SOL * 5,
    })

    const { instruction } = await resetStakeInstruction({
      program,
      configAccount,
      stakeAccount,
      voteAccount,
      settlementAccount: fakeSettlement,
    })
    await provider.sendIx([], instruction)

    const epochNow = await currentEpoch(provider)
    const [bondsAuth] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const [stakeAccountData] = await getAndCheckStakeAccount(
      provider,
      stakeAccount,
      StakeStates.Delegated,
    )
    assert(stakeAccountData.Stake)
    const {
      stake: { delegation },
      meta,
    } = stakeAccountData.Stake
    expect(delegation.voterPubkey).toEqual(voteAccount)
    expect(delegation.activationEpoch).toEqual(epochNow)
    expect(delegation.deactivationEpoch).toEqual(U64_MAX)
    expect(meta.authorized.staker).toEqual(bondsAuth)
    expect(meta.authorized.withdrawer).toEqual(bondsAuth)
  })

  it('reset active settlement stake account', async () => {
    const fakeSettlement = Keypair.generate().publicKey
    const stakeAccount = await createSettlementFundedDelegatedStake({
      program,
      provider,
      configAccount,
      settlementAccount: fakeSettlement,
      voteAccount,
      lamports: LAMPORTS_PER_SOL * 5,
    })
    // one epoch later the stake is effective and the stake program refuses to delegate it again
    await warpToNextEpoch(provider)
    const [before] = await getAndCheckStakeAccount(
      provider,
      stakeAccount,
      StakeStates.Delegated,
    )
    assert(before.Stake)
    expect(before.Stake.stake.delegation.deactivationEpoch).toEqual(U64_MAX)

    const { instruction } = await resetStakeInstruction({
      program,
      configAccount,
      stakeAccount,
      voteAccount,
      settlementAccount: fakeSettlement,
    })
    await provider.sendIx([], instruction)

    const [bondsAuth] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const [stakeAccountData] = await getAndCheckStakeAccount(
      provider,
      stakeAccount,
      StakeStates.Delegated,
    )
    assert(stakeAccountData.Stake)
    expect(stakeAccountData.Stake.meta.authorized.staker).toEqual(bondsAuth)
    expect(stakeAccountData.Stake.meta.authorized.withdrawer).toEqual(bondsAuth)
    expect(stakeAccountData.Stake.stake.delegation).toEqual(
      before.Stake.stake.delegation,
    )
  })

  it('reset deactivated settlement stake account', async () => {
    const fakeSettlement = Keypair.generate().publicKey
    const { stakeAccount, staker, withdrawer } = await delegatedStakeAccount({
      provider,
      voteAccountToDelegate: voteAccount,
    })
    await warpToNextEpoch(provider)
    await provider.sendIx(
      [staker],
      StakeProgram.deactivate({
        stakePubkey: stakeAccount,
        authorizedPubkey: staker.publicKey,
      }),
    )
    const [bondsAuth] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const [settlementAuth] = settlementStakerAuthority(
      fakeSettlement,
      program.programId,
    )
    await authorizeStakeAccount({
      provider,
      stakeAccount,
      authority: withdrawer,
      staker: settlementAuth,
      withdrawer: bondsAuth,
    })
    await warpToNextEpoch(provider)

    const { instruction } = await resetStakeInstruction({
      program,
      configAccount,
      stakeAccount,
      voteAccount,
      settlementAccount: fakeSettlement,
    })
    await provider.sendIx([], instruction)

    const epochNow = await currentEpoch(provider)
    const [stakeAccountData] = await getAndCheckStakeAccount(
      provider,
      stakeAccount,
      StakeStates.Delegated,
    )
    assert(stakeAccountData.Stake)
    const {
      stake: { delegation },
      meta,
    } = stakeAccountData.Stake
    expect(delegation.voterPubkey).toEqual(voteAccount)
    expect(delegation.activationEpoch).toEqual(epochNow)
    expect(delegation.deactivationEpoch).toEqual(U64_MAX)
    expect(meta.authorized.staker).toEqual(bondsAuth)
    expect(meta.authorized.withdrawer).toEqual(bondsAuth)
  })

  it.each([
    { below: 0, delegated: true },
    { below: 1, delegated: false },
  ])(
    'reset deactivated stake $below lamports below the minimal size, delegated: $delegated',
    async ({ below, delegated }) => {
      const fakeSettlement = Keypair.generate().publicKey
      const { minimumStakeLamports } = await getConfig(program, configAccount)
      const minimalSize =
        (await getRentExemptStake(provider)) + minimumStakeLamports.toNumber()
      const { stakeAccount, staker, withdrawer } = await delegatedStakeAccount({
        provider,
        voteAccountToDelegate: voteAccount,
        lamports: minimalSize,
      })
      await warpToNextEpoch(provider)
      await provider.sendIx(
        [staker],
        StakeProgram.deactivate({
          stakePubkey: stakeAccount,
          authorizedPubkey: staker.publicKey,
        }),
      )
      await warpToNextEpoch(provider)
      if (below > 0) {
        await provider.sendIx(
          [withdrawer],
          StakeProgram.withdraw({
            stakePubkey: stakeAccount,
            authorizedPubkey: withdrawer.publicKey,
            toPubkey: provider.walletPubkey,
            lamports: below,
          }),
        )
      }
      const [bondsAuth] = bondsWithdrawerAuthority(
        configAccount,
        program.programId,
      )
      await authorizeStakeAccount({
        provider,
        stakeAccount,
        authority: withdrawer,
        staker: settlementStakerAuthority(fakeSettlement, program.programId)[0],
        withdrawer: bondsAuth,
      })
      const [before] = await getAndCheckStakeAccount(
        provider,
        stakeAccount,
        StakeStates.Delegated,
      )
      assert(before.Stake)

      const { instruction } = await resetStakeInstruction({
        program,
        configAccount,
        stakeAccount,
        voteAccount,
        settlementAccount: fakeSettlement,
      })
      await provider.sendIx([], instruction)

      const [after] = await getAndCheckStakeAccount(
        provider,
        stakeAccount,
        StakeStates.Delegated,
      )
      assert(after.Stake)
      expect(after.Stake.meta.authorized.staker).toEqual(bondsAuth)
      expect(
        (await provider.connection.getAccountInfo(stakeAccount))?.lamports,
      ).toEqual(minimalSize - below)
      const { delegation } = after.Stake.stake
      expect({
        voter: delegation.voterPubkey,
        activationEpoch: delegation.activationEpoch.toString(),
        deactivationEpoch: delegation.deactivationEpoch.toString(),
      }).toEqual(
        delegated
          ? {
              voter: voteAccount,
              activationEpoch: (await currentEpoch(provider)).toString(),
              deactivationEpoch: U64_MAX.toString(),
            }
          : {
              voter: before.Stake.stake.delegation.voterPubkey,
              activationEpoch:
                before.Stake.stake.delegation.activationEpoch.toString(),
              deactivationEpoch:
                before.Stake.stake.delegation.deactivationEpoch.toString(),
            },
      )
    },
  )

  it('reset stake from non-existing vote account', async () => {
    const fakeSettlement = Keypair.generate().publicKey
    const stakeAccount = await createSettlementFundedDelegatedStake({
      program,
      provider,
      configAccount,
      settlementAccount: fakeSettlement,
      voteAccount,
      lamports: LAMPORTS_PER_SOL * 5,
    })

    await removeVoteAccount({ provider, voteAccount, authorizedWithdrawer })

    expect(await provider.connection.getAccountInfo(voteAccount)).toBeNull()

    const { instruction } = await resetStakeInstruction({
      program,
      configAccount,
      stakeAccount,
      voteAccount,
      settlementAccount: fakeSettlement,
    })
    await provider.sendIx([], instruction)

    const epochNow = await currentEpoch(provider)
    const [bondsAuth] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const [stakeAccountData] = await getAndCheckStakeAccount(
      provider,
      stakeAccount,
      StakeStates.Delegated,
    )
    assert(stakeAccountData.Stake)
    const {
      stake: { delegation },
      meta,
    } = stakeAccountData.Stake
    expect(delegation.voterPubkey).toEqual(voteAccount)
    expect(delegation.activationEpoch).toEqual(epochNow)
    expect(delegation.deactivationEpoch).toEqual(U64_MAX)
    expect(meta.authorized.staker).toEqual(bondsAuth)
    expect(meta.authorized.withdrawer).toEqual(bondsAuth)
  })

  it('cannot reset stake when not delegated', async () => {
    const fakeSettlement = Keypair.generate().publicKey
    const stakeAccount = await createSettlementFundedInitializedStake({
      program,
      provider,
      configAccount,
      settlementAccount: fakeSettlement,
      lamports: LAMPORTS_PER_SOL * 2,
    })
    const { instruction } = await resetStakeInstruction({
      program,
      configAccount,
      stakeAccount,
      voteAccount,
      settlementAccount: fakeSettlement,
    })
    try {
      await provider.sendIx([], instruction)
      throw new Error('Expected error; stake is not delegated')
    } catch (e) {
      verifyError(e, Errors, 6019, 'not delegated')
    }
  })

  it('cannot reset stake account not funded to a settlement', async () => {
    const fakeSettlement = Keypair.generate().publicKey
    const stakeAccount = await createBondsFundedStakeAccount({
      program,
      provider,
      configAccount,
      voteAccount,
      lamports: LAMPORTS_PER_SOL * 5,
    })

    const { instruction } = await resetStakeInstruction({
      program,
      configAccount,
      stakeAccount,
      voteAccount,
      settlementAccount: fakeSettlement,
    })
    try {
      await provider.sendIx([], instruction)
      throw new Error(
        'Expected error as stake account is not funded to a settlement',
      )
    } catch (e) {
      verifyError(e, Errors, 6046, 'Stake account staker authority mismatches')
    }
  })

  it('cannot reset with existing settlement', async () => {
    const { settlementAccount } = await executeInitSettlement({
      configAccount: configAccount,
      program,
      provider,
      voteAccount,
      operatorAuthority,
      currentEpoch: await currentEpoch(provider),
    })
    const stakeAccount = await createSettlementFundedDelegatedStake({
      program,
      provider,
      configAccount,
      settlementAccount: settlementAccount,
      voteAccount,
      lamports: LAMPORTS_PER_SOL * 5,
    })

    const { instruction } = await resetStakeInstruction({
      program,
      configAccount,
      stakeAccount,
      voteAccount,
      settlementAccount,
    })
    try {
      await provider.sendIx([], instruction)
      throw new Error('Expected error; settlement account exists')
    } catch (e) {
      verifyError(e, Errors, 6027, 'Settlement has to be closed')
    }
  })
})
