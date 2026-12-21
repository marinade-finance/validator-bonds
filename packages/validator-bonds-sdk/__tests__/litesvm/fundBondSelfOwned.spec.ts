import { verifyError } from '@marinade.finance/anchor-common'
import {
  Keypair,
  LAMPORTS_PER_SOL,
  PublicKey,
  StakeProgram,
} from '@solana/web3.js'
import BN from 'bn.js'

import {
  StakeActivationState,
  executeIx,
  initLiteSvmTest,
  stakeActivation,
  warpToEpoch,
  warpToNextEpoch,
} from './litesvm'
import {
  Errors,
  FUND_BOND_EVENT,
  bondsWithdrawerAuthority,
  emergencyPauseInstruction,
  fundBondSelfOwnedInstruction,
  getBond,
  isEventData,
} from '../../src'
import { executeTxWithError, getSecureRandomInt } from '../utils/helpers'
import {
  StakeStates,
  authorizeStakeAccount,
  createDelegatedStakeAccount,
  createInitializedStakeAccount,
  createSettlementFundedDelegatedStake,
  createVoteAccount,
  delegatedStakeAccount,
  getAndCheckStakeAccount,
} from '../utils/staking'
import {
  executeConfigureConfigInstruction,
  executeInitBondInstruction,
  executeInitConfigInstruction,
} from '../utils/testTransactions'

import type { LiteSvmProvider } from './litesvm'
import type { Bond, ValidatorBondsProgram } from '../../src'
import type { ProgramAccount } from '@coral-xyz/anchor'

describe('Validator Bonds fund bond self owned stake account', () => {
  let provider: LiteSvmProvider
  let program: ValidatorBondsProgram
  let configAccount: PublicKey
  let adminAuthority: Keypair
  let bond: ProgramAccount<Bond>
  let bondsAuth: PublicKey
  const startUpEpoch = getSecureRandomInt(100, 200)
  const stakeLamports = 2 * LAMPORTS_PER_SOL

  beforeAll(() => {
    ;({ provider, program } = initLiteSvmTest())
    warpToEpoch(provider, startUpEpoch)
  })

  beforeEach(async () => {
    ;({ configAccount, adminAuthority } = await executeInitConfigInstruction({
      program,
      provider,
    }))
    const { voteAccount, validatorIdentity } = await createVoteAccount({
      provider,
    })
    const { bondAccount } = await executeInitBondInstruction({
      program,
      provider,
      configAccount,
      voteAccount,
      validatorIdentity,
    })
    bond = {
      publicKey: bondAccount,
      account: await getBond(program, bondAccount),
    }
    ;[bondsAuth] = bondsWithdrawerAuthority(configAccount, program.programId)
  })

  async function bondOwnedStake({
    staker = bond.publicKey,
    withdrawer = bond.publicKey,
    voteAccount = bond.account.voteAccount,
  }: {
    staker?: PublicKey
    withdrawer?: PublicKey
    voteAccount?: PublicKey
  } = {}): Promise<PublicKey> {
    const stakeAccount = await createDelegatedStakeAccount({
      provider,
      lamports: stakeLamports,
      voteAccount,
      withdrawer,
      staker,
    })
    await expectAuthorities(stakeAccount, staker, withdrawer)
    return stakeAccount
  }

  async function expectAuthorities(
    stakeAccount: PublicKey,
    staker: PublicKey,
    withdrawer: PublicKey,
  ) {
    const [data] = await getAndCheckStakeAccount(
      provider,
      stakeAccount,
      StakeStates.Delegated,
    )
    expect(data.Stake?.meta.authorized.staker).toEqual(staker)
    expect(data.Stake?.meta.authorized.withdrawer).toEqual(withdrawer)
  }

  async function adoptIx(
    stakeAccount: PublicKey,
    bondAccount = bond.publicKey,
  ) {
    const { instruction } = await fundBondSelfOwnedInstruction({
      program,
      configAccount,
      bondAccount,
      stakeAccount,
    })
    return instruction
  }

  async function expectError(
    stakeAccount: PublicKey,
    code: number,
    message: string,
  ) {
    const instruction = await adoptIx(stakeAccount)
    try {
      await provider.sendIx([], instruction)
      throw new Error(`failure expected: ${message}`)
    } catch (e) {
      verifyError(e, Errors, code, message)
    }
  }

  it('funds active stake account owned by the bond', async () => {
    const stakeAccount = await bondOwnedStake()
    await warpToNextEpoch(provider)
    expect(await stakeActivation(provider, stakeAccount)).toEqual(
      StakeActivationState.Activated,
    )

    const result = await executeIx(
      provider,
      [provider.wallet],
      await adoptIx(stakeAccount),
    )

    const [data, info] = await getAndCheckStakeAccount(
      provider,
      stakeAccount,
      StakeStates.Delegated,
    )
    expect(info.lamports).toEqual(stakeLamports)
    expect(data.Stake?.meta.authorized.staker).toEqual(bondsAuth)
    expect(data.Stake?.meta.authorized.withdrawer).toEqual(bondsAuth)
    expect(data.Stake?.stake.delegation.voterPubkey).toEqual(
      bond.account.voteAccount,
    )
    expect(data.Stake?.meta.lockup).toEqual({
      custodian: PublicKey.default,
      epoch: new BN(0),
      unixTimestamp: new BN(0),
    })

    const events = result.innerInstructions
      .filter(
        ix => ix.programId.equals(program.programId) && isEventData(ix.data),
      )
      .map(ix =>
        program.coder.events.decode(ix.data.subarray(8).toString('base64')),
      )
    expect(events).toHaveLength(1)
    expect(events[0]?.name).toEqual(FUND_BOND_EVENT)
    const event = events[0]?.data as Record<string, unknown>
    expect(event.bond).toEqual(bond.publicKey)
    expect(event.voteAccount).toEqual(bond.account.voteAccount)
    expect(event.stakeAccount).toEqual(stakeAccount)
    expect(event.stakeAuthoritySigner).toEqual(bond.publicKey)
    expect((event.depositedAmount as BN).toNumber()).toEqual(stakeLamports)

    await warpToNextEpoch(provider)
    await expectError(stakeAccount, 6012, 'Wrong withdrawer authority')
  })

  it('funds stake account with withdrawer bond and another staker', async () => {
    const stakeAccount = await bondOwnedStake({
      staker: Keypair.generate().publicKey,
    })
    await provider.sendIx([], await adoptIx(stakeAccount))
    await expectAuthorities(stakeAccount, bondsAuth, bondsAuth)
  })

  it('funds activating stake account', async () => {
    const stakeAccount = await bondOwnedStake()
    expect(await stakeActivation(provider, stakeAccount)).toEqual(
      StakeActivationState.Activating,
    )
    await provider.sendIx([], await adoptIx(stakeAccount))
    await expectAuthorities(stakeAccount, bondsAuth, bondsAuth)
  })

  it('cannot fund stake account owned by another bond', async () => {
    const { voteAccount, validatorIdentity } = await createVoteAccount({
      provider,
    })
    const { bondAccount: otherBond } = await executeInitBondInstruction({
      program,
      provider,
      configAccount,
      voteAccount,
      validatorIdentity,
    })
    const stakeAccount = await bondOwnedStake({
      staker: otherBond,
      withdrawer: otherBond,
    })
    await expectError(stakeAccount, 6012, 'Wrong withdrawer authority')

    const instruction = await adoptIx(stakeAccount, otherBond)
    try {
      await provider.sendIx([], instruction)
      throw new Error('failure expected as delegated to the first bond')
    } catch (e) {
      verifyError(e, Errors, 6020, 'delegated to a wrong validator')
    }
    await expectAuthorities(stakeAccount, otherBond, otherBond)
  })

  it('cannot fund stake account with an arbitrary withdrawer', async () => {
    const withdrawer = Keypair.generate().publicKey
    const stakeAccount = await bondOwnedStake({ withdrawer })
    await expectError(stakeAccount, 6012, 'Wrong withdrawer authority')
  })

  it('cannot fund stake account delegated to another vote account', async () => {
    const { voteAccount } = await createVoteAccount({ provider })
    const stakeAccount = await bondOwnedStake({ voteAccount })
    await expectError(stakeAccount, 6020, 'delegated to a wrong validator')
  })

  it('cannot fund locked stake account', async () => {
    const custodian = Keypair.generate()
    const { stakeAccount, withdrawer } = await delegatedStakeAccount({
      provider,
      lamports: stakeLamports,
      voteAccountToDelegate: bond.account.voteAccount,
      lockup: {
        custodian: custodian.publicKey,
        epoch: Number(provider.getClock().epoch) + 10,
        unixTimestamp: 0,
      },
    })
    await authorizeStakeAccount({
      provider,
      stakeAccount,
      authority: withdrawer,
      staker: bond.publicKey,
      withdrawer: bond.publicKey,
      custodian,
    })
    await expectAuthorities(stakeAccount, bond.publicKey, bond.publicKey)
    await expectError(stakeAccount, 6030, 'stake account is locked-up')
  })

  it('cannot fund deactivated stake account', async () => {
    const { stakeAccount, staker, withdrawer } = await delegatedStakeAccount({
      provider,
      lamports: stakeLamports,
      voteAccountToDelegate: bond.account.voteAccount,
    })
    await warpToNextEpoch(provider)
    const deactivateIx = StakeProgram.deactivate({
      stakePubkey: stakeAccount,
      authorizedPubkey: staker.publicKey,
    })
    await provider.sendIx([provider.wallet, staker], deactivateIx)
    await authorizeStakeAccount({
      provider,
      stakeAccount,
      authority: withdrawer,
      staker: bond.publicKey,
      withdrawer: bond.publicKey,
    })
    await warpToNextEpoch(provider)
    await expectAuthorities(stakeAccount, bond.publicKey, bond.publicKey)
    await expectError(stakeAccount, 6064, 'not activating or activated')
  })

  it('cannot fund initialized not delegated stake account', async () => {
    const { stakeAccount } = await createInitializedStakeAccount({
      provider,
      staker: bond.publicKey,
      withdrawer: bond.publicKey,
    })
    await expectError(stakeAccount, 6019, 'cannot be used for bonds')
  })

  it('cannot fund stake account funded to settlement', async () => {
    const stakeAccount = await createSettlementFundedDelegatedStake({
      program,
      provider,
      configAccount,
      settlementAccount: Keypair.generate().publicKey,
      voteAccount: bond.account.voteAccount,
      lamports: stakeLamports,
    })
    await expectError(stakeAccount, 6012, 'Wrong withdrawer authority')
  })

  it('cannot fund when program is paused', async () => {
    const stakeAccount = await bondOwnedStake()
    const pauseAuthority = Keypair.generate()
    await executeConfigureConfigInstruction({
      program,
      provider,
      configAccount,
      adminAuthority,
      newPauseAuthority: pauseAuthority.publicKey,
    })
    const { instruction: pauseIx } = await emergencyPauseInstruction({
      program,
      configAccount,
      pauseAuthority: pauseAuthority.publicKey,
    })
    await provider.sendIx([pauseAuthority], pauseIx)
    await expectError(stakeAccount, 6054, 'Emergency Pause is Active')
    await expectAuthorities(stakeAccount, bond.publicKey, bond.publicKey)
  })

  it('cannot fund with bond of another config', async () => {
    const { configAccount: otherConfig } = await executeInitConfigInstruction({
      program,
      provider,
    })
    const stakeAccount = await bondOwnedStake()
    const { instruction } = await fundBondSelfOwnedInstruction({
      program,
      configAccount: otherConfig,
      bondAccount: bond.publicKey,
      stakeAccount,
    })
    await executeTxWithError(
      provider,
      'bond of another config',
      'caused by account: bond. Error Code: ConstraintSeeds',
      [],
      instruction,
    )
    await expectAuthorities(stakeAccount, bond.publicKey, bond.publicKey)
  })
})
