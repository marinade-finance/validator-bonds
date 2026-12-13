import { verifyError } from '@marinade.finance/anchor-common'
import { U64_MAX, pubkey, signer } from '@marinade.finance/web3js-1x'
import {
  LAMPORTS_PER_SOL,
  PublicKey,
  SYSVAR_CLOCK_PUBKEY,
  SYSVAR_STAKE_HISTORY_PUBKEY,
  StakeProgram,
  Transaction,
} from '@solana/web3.js'

import {
  assertNotExist,
  currentEpoch,
  warpToEpoch,
  warpToNextEpoch,
} from './litesvm'
import { initLiteSvmTest } from './litesvm'
import {
  Errors,
  bondAddress,
  mergeStakeInstruction,
  settlementAddress,
  settlementStakerAuthority,
  bondsWithdrawerAuthority,
  minimalSizeStakeAccount,
  getConfig,
  getSettlement,
  fundSettlementInstruction,
  getStakeAccount,
} from '../../src'
import { getSecureRandomInt } from '../utils/helpers'
import {
  authorizeStakeAccount,
  createVoteAccount,
  delegatedStakeAccount,
  createInitializedStakeAccount,
  getAndCheckStakeAccount,
  StakeStates,
  createBondsFundedStakeAccount,
  createSettlementFundedDelegatedStake,
} from '../utils/staking'
import {
  executeInitBondInstruction,
  executeInitConfigInstruction,
  executeInitSettlement,
  executeWithdraw,
} from '../utils/testTransactions'

import type { LiteSvmProvider } from './litesvm'
import type { ValidatorBondsProgram } from '../../src'
import type { Keypair } from '@solana/web3.js'

describe('Staking merge verification/investigation', () => {
  let provider: LiteSvmProvider
  let program: ValidatorBondsProgram
  let configAccount: PublicKey
  let operatorAuthority: Keypair
  const startUpEpoch = getSecureRandomInt(100, 200)

  beforeAll(() => {
    ;({ provider, program } = initLiteSvmTest())
    warpToEpoch(provider, startUpEpoch)
  })

  beforeEach(async () => {
    ;({ configAccount, operatorAuthority } = await executeInitConfigInstruction(
      {
        program,
        provider,
        // funding runs two epochs after the settlement init
        epochsToClaimSettlement: 10,
      },
    ))
  })

  it('cannot merge with withdrawer authority not belonging to bonds', async () => {
    const { stakeAccount: nonDelegatedStakeAccount, staker } =
      await createInitializedStakeAccount({ provider })
    const { stakeAccount: nonDelegatedStakeAccount2 } =
      await createInitializedStakeAccount({ provider, staker })
    const instruction = await program.methods
      .mergeStake({
        settlement: PublicKey.default,
      })
      .accountsPartial({
        program: program.programId,
        config: configAccount,
        sourceStake: nonDelegatedStakeAccount2,
        destinationStake: nonDelegatedStakeAccount,
        stakerAuthority: pubkey(staker),
        stakeHistory: SYSVAR_STAKE_HISTORY_PUBKEY,
        clock: SYSVAR_CLOCK_PUBKEY,
        stakeProgram: StakeProgram.programId,
      })
      .instruction()
    const transaction = new Transaction().add(instruction)
    try {
      await provider.sendIx([], transaction)
      throw new Error(
        'failure expected as accounts are not owned by bonds program',
      )
    } catch (e) {
      verifyError(e, Errors, 6045, 'does not belong to bonds program')
    }
  })

  it('cannot merge same and with wrong withdrawer authorities', async () => {
    const [bondWithdrawer] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const { stakeAccount: nonDelegatedStakeAccount, staker } =
      await createInitializedStakeAccount({
        provider,
        withdrawer: bondWithdrawer,
      })
    const { stakeAccount: nonDelegatedStakeAccount2 } =
      await createInitializedStakeAccount({
        provider,
        withdrawer: bondWithdrawer,
        staker,
      })
    const { instruction: ixSameAccounts } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: nonDelegatedStakeAccount,
      destinationStakeAccount: nonDelegatedStakeAccount,
    })
    try {
      await provider.sendIx([], ixSameAccounts)
      throw new Error('failure expected; trying to merge the same accounts')
    } catch (e) {
      verifyError(e, Errors, 6056, 'Source and destination cannot be the same')
    }

    const { instruction: ixNonBondStaker } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: nonDelegatedStakeAccount2,
      destinationStakeAccount: nonDelegatedStakeAccount,
      stakerAuthority: pubkey(staker),
      settlementAccount: nonDelegatedStakeAccount,
    })
    try {
      await provider.sendIx([], ixNonBondStaker)
      throw new Error('failure expected; non bond staker')
    } catch (e) {
      verifyError(e, Errors, 6044, 'staker does not match')
    }
  })

  it('merge possible when both is non delegated', async () => {
    const [bondWithdrawer] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const { stakeAccount: nonDelegatedStakeAccount } =
      await createInitializedStakeAccount({
        provider,
        withdrawer: bondWithdrawer,
        staker: bondWithdrawer,
      })
    const { stakeAccount: nonDelegatedStakeAccount2 } =
      await createInitializedStakeAccount({
        provider,
        withdrawer: bondWithdrawer,
        staker: bondWithdrawer,
      })
    const { stakeAccount: delegatedStake, withdrawer } =
      await delegatedStakeAccount({
        provider,
      })
    await authorizeStakeAccount({
      provider,
      authority: withdrawer,
      stakeAccount: delegatedStake,
      staker: bondWithdrawer,
      withdrawer: bondWithdrawer,
    })

    const { instruction: ixNonDelegatedAndDelegated } =
      await mergeStakeInstruction({
        program,
        configAccount,
        sourceStakeAccount: delegatedStake,
        destinationStakeAccount: nonDelegatedStakeAccount2,
      })
    try {
      await provider.sendIx([], ixNonDelegatedAndDelegated)
      throw new Error('failure expected; delegated and non-delegated')
    } catch (e) {
      verifyError(
        e,
        Errors,
        6047,
        'Delegation of provided stake account mismatches',
      )
    }

    const { instruction: ixNonDelegated } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: nonDelegatedStakeAccount,
      destinationStakeAccount: nonDelegatedStakeAccount2,
    })
    await provider.sendIx([], ixNonDelegated)
  })

  it('cannot merge different delegation', async () => {
    const [bondWithdrawer] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const { stakeAccount: stakeAccount1, withdrawer: withdrawer1 } =
      await delegatedStakeAccount({
        provider,
        lamports: 6 * LAMPORTS_PER_SOL,
        lockup: undefined,
      })
    await authorizeStakeAccount({
      provider,
      authority: withdrawer1,
      stakeAccount: stakeAccount1,
      staker: bondWithdrawer,
      withdrawer: bondWithdrawer,
    })

    const { stakeAccount: stakeAccount2, withdrawer: withdrawer2 } =
      await delegatedStakeAccount({
        provider,
        lamports: 3 * LAMPORTS_PER_SOL,
        lockup: undefined,
      })
    await authorizeStakeAccount({
      provider,
      authority: withdrawer2,
      stakeAccount: stakeAccount2,
      staker: bondWithdrawer,
      withdrawer: bondWithdrawer,
    })

    const { instruction } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: stakeAccount2,
      destinationStakeAccount: stakeAccount1,
    })
    try {
      await provider.sendIx([], instruction)
      throw new Error('failure expected; wrong delegation')
    } catch (e) {
      verifyError(
        e,
        Errors,
        6047,
        'Delegation of provided stake account mismatches',
      )
    }
    const { instruction: instruction2 } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: stakeAccount1,
      destinationStakeAccount: stakeAccount2,
    })
    try {
      await provider.sendIx([], instruction2)
      throw new Error('failure expected; wrong delegation')
    } catch (e) {
      verifyError(
        e,
        Errors,
        6047,
        'Delegation of provided stake account mismatches',
      )
    }
  })

  it('cannot merge different deactivated delegation', async () => {
    const [bondWithdrawer] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const {
      stakeAccount: stakeAccount1,
      withdrawer: withdrawer1,
      staker: staker1,
      voteAccount: voteAccount1,
    } = await delegatedStakeAccount({
      provider,
      lamports: 6 * LAMPORTS_PER_SOL,
      lockup: undefined,
    })
    const {
      stakeAccount: stakeAccount2,
      withdrawer: withdrawer2,
      staker: staker2,
      voteAccount: voteAccount2,
    } = await delegatedStakeAccount({
      provider,
      lamports: 3 * LAMPORTS_PER_SOL,
      lockup: undefined,
    })

    // warp to make the funds effective in stake account
    warpToEpoch(provider, Number(provider.getClock().epoch) + 1)
    const deactivate1Ix = StakeProgram.deactivate({
      stakePubkey: stakeAccount1,
      authorizedPubkey: staker1.publicKey,
    })
    const deactivate2Ix = StakeProgram.deactivate({
      stakePubkey: stakeAccount2,
      authorizedPubkey: staker2.publicKey,
    })
    await provider.sendIx([staker1, staker2], deactivate1Ix, deactivate2Ix)
    // deactivated but funds are still effective, withdraw cannot work
    try {
      const withdrawIx = StakeProgram.withdraw({
        stakePubkey: stakeAccount1,
        authorizedPubkey: withdrawer1.publicKey,
        lamports: 1,
        toPubkey: provider.walletPubkey,
      })
      await provider.sendIx([withdrawer1], withdrawIx)
      throw new Error('failure expected; funds still effective')
    } catch (e) {
      if (
        !(e as Error).message.includes('insufficient funds for instruction')
      ) {
        console.error(
          'Expected failure as stake account funds are still effective, ' +
            `failure happens but with a wrong message: '${
              (e as Error).message
            }'`,
        )
        throw e
      }
    }
    // making funds ineffective, withdraw works
    warpToEpoch(provider, Number(provider.getClock().epoch) + 1)
    await executeWithdraw(provider, stakeAccount1, withdrawer1, undefined, 1)

    await authorizeStakeAccount({
      provider,
      stakeAccount: stakeAccount1,
      authority: withdrawer1,
      staker: bondWithdrawer,
      withdrawer: bondWithdrawer,
    })
    await authorizeStakeAccount({
      provider,
      stakeAccount: stakeAccount2,
      authority: withdrawer2,
      staker: bondWithdrawer,
      withdrawer: bondWithdrawer,
    })

    const [stakeAccount1Data] = await getAndCheckStakeAccount(
      provider,
      stakeAccount1,
      StakeStates.Delegated,
    )
    expect(stakeAccount1Data.Stake?.stake.delegation.voterPubkey).toEqual(
      voteAccount1,
    )
    const [stakeAccount2Data] = await getAndCheckStakeAccount(
      provider,
      stakeAccount2,
      StakeStates.Delegated,
    )
    expect(stakeAccount2Data.Stake?.stake.delegation.voterPubkey).toEqual(
      voteAccount2,
    )

    const { instruction } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: stakeAccount2,
      destinationStakeAccount: stakeAccount1,
    })
    try {
      await provider.sendIx([], instruction)
      throw new Error('failure expected; wrong delegation')
    } catch (e) {
      verifyError(
        e,
        Errors,
        6047,
        'Delegation of provided stake account mismatches',
      )
    }
    const { instruction: instruction2 } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: stakeAccount1,
      destinationStakeAccount: stakeAccount2,
    })
    try {
      await provider.sendIx([], instruction2)
      throw new Error('failure expected; wrong delegation')
    } catch (e) {
      verifyError(
        e,
        Errors,
        6047,
        'Delegation of provided stake account mismatches',
      )
    }
  })

  it('cannot merge settlement and bond authority', async () => {
    const voteAccount = (await createVoteAccount({ provider })).voteAccount
    const [bondWithdrawer] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const currentEpoch = provider.getClock().epoch
    const [bond] = bondAddress(configAccount, program.programId)
    const [settlement] = settlementAddress(
      bond,
      Uint8Array.from([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]),
      currentEpoch,
      program.programId,
    )
    const [settlementStaker] = settlementStakerAuthority(
      settlement,
      program.programId,
    )
    const { stakeAccount: stakeAccount1, withdrawer: withdrawer1 } =
      await delegatedStakeAccount({
        provider,
        lamports: 6 * LAMPORTS_PER_SOL,
        lockup: undefined,
        voteAccountToDelegate: voteAccount,
      })
    await authorizeStakeAccount({
      provider,
      authority: withdrawer1,
      stakeAccount: stakeAccount1,
      withdrawer: bondWithdrawer,
      staker: bondWithdrawer,
    })

    const { stakeAccount: stakeAccount2, withdrawer: withdrawer2 } =
      await delegatedStakeAccount({
        provider,
        lamports: 3 * LAMPORTS_PER_SOL,
        lockup: undefined,
        voteAccountToDelegate: voteAccount,
      })
    await authorizeStakeAccount({
      provider,
      authority: withdrawer2,
      stakeAccount: stakeAccount2,
      withdrawer: bondWithdrawer,
      staker: settlementStaker,
    })

    const { instruction } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: stakeAccount2,
      destinationStakeAccount: stakeAccount1,
    })
    try {
      await provider.sendIx([], instruction)
      throw new Error('failure expected; wrong authorities')
    } catch (e) {
      verifyError(e, Errors, 6044, 'staker does not match')
    }
    const { instruction: instruction2 } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: stakeAccount1,
      destinationStakeAccount: stakeAccount2,
    })
    try {
      await provider.sendIx([], instruction2)
      throw new Error('failure expected; wrong authorities')
    } catch (e) {
      verifyError(e, Errors, 6044, 'staker does not match')
    }
  })

  it('merging when funded to bond', async () => {
    const [bondWithdrawer] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const {
      stakeAccount: stakeAccount1,
      withdrawer: withdrawer1,
      voteAccount,
    } = await delegatedStakeAccount({
      provider,
      lamports: 6 * LAMPORTS_PER_SOL,
      lockup: undefined,
    })
    await authorizeStakeAccount({
      provider,
      authority: withdrawer1,
      stakeAccount: stakeAccount1,
      staker: bondWithdrawer,
      withdrawer: bondWithdrawer,
    })

    const { stakeAccount: stakeAccount2, withdrawer: withdrawer2 } =
      await delegatedStakeAccount({
        provider,
        lamports: 3 * LAMPORTS_PER_SOL,
        lockup: undefined,
        voteAccountToDelegate: voteAccount,
      })
    await authorizeStakeAccount({
      provider,
      authority: withdrawer2,
      stakeAccount: stakeAccount2,
      staker: bondWithdrawer,
      withdrawer: bondWithdrawer,
    })
    const { instruction } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: stakeAccount2,
      destinationStakeAccount: stakeAccount1,
    })
    await provider.sendIx([], instruction)

    await assertNotExist(provider, stakeAccount2)
    const stakeAccount = await provider.connection.getAccountInfo(stakeAccount1)
    expect(stakeAccount?.lamports).toEqual(9 * LAMPORTS_PER_SOL)
  })

  it('merging when funded to settlement', async () => {
    const { voteAccount, validatorIdentity } = await createVoteAccount({
      provider,
    })
    await executeInitBondInstruction({
      program,
      provider,
      configAccount,
      voteAccount,
      validatorIdentity,
    })
    const config = await getConfig(program, configAccount)

    const epoch = await currentEpoch(provider)
    const maxTotalClaim = LAMPORTS_PER_SOL * 10
    const { settlementAccount } = await executeInitSettlement({
      configAccount,
      program,
      provider,
      voteAccount,
      operatorAuthority,
      maxTotalClaim,
      currentEpoch: epoch,
    })

    const stakeAccountMinimalAmount = minimalSizeStakeAccount(
      config.minimumStakeLamports,
    ).toNumber()
    const lamportsToFund1 = maxTotalClaim / 2 + 2 * LAMPORTS_PER_SOL
    const lamportsToFund2 =
      maxTotalClaim -
      lamportsToFund1 +
      2 * stakeAccountMinimalAmount +
      1 * LAMPORTS_PER_SOL

    const stakeAccount1 = await createBondsFundedStakeAccountActivated(
      voteAccount,
      lamportsToFund1,
    )
    const stakeAccountData1 =
      await provider.connection.getAccountInfo(stakeAccount1)
    expect(stakeAccountData1?.lamports).toEqual(lamportsToFund1)
    const stakeAccount2 = await createBondsFundedStakeAccountActivated(
      voteAccount,
      lamportsToFund2,
    )
    const stakeAccountData2 =
      await provider.connection.getAccountInfo(stakeAccount2)
    expect(stakeAccountData2?.lamports).toEqual(lamportsToFund2)

    const settlementData = await getSettlement(program, settlementAccount)
    expect(settlementData.lamportsFunded).toEqual(0)

    const { instruction: ix1, splitStakeAccount: split1 } =
      await fundSettlementInstruction({
        program,
        settlementAccount,
        stakeAccount: stakeAccount1,
      })
    const { instruction: ix2, splitStakeAccount: split2 } =
      await fundSettlementInstruction({
        program,
        settlementAccount,
        stakeAccount: stakeAccount2,
      })
    await provider.sendIx(
      [signer(split1), signer(split2), operatorAuthority],
      ix1,
      ix2,
    )

    let settlement = await getSettlement(program, settlementAccount)
    // the amount in stake accounts were set to over-fund by 1 sol that cannot be
    // split to a separate stake account and this one SOL is thus funded on top of required
    expect(settlement.lamportsFunded).toEqual(
      maxTotalClaim + 1 * LAMPORTS_PER_SOL,
    )

    const [withdrawerAuthority] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const [stakerAuthority] = settlementStakerAuthority(
      settlementAccount,
      program.programId,
    )
    let stakeAccount1Data = await getStakeAccount(
      program.provider,
      stakeAccount1,
      epoch,
    )
    const stakeAccount2Data = await getStakeAccount(
      program.provider,
      stakeAccount2,
      epoch,
    )
    expect(stakeAccount1Data.balanceLamports).toEqual(lamportsToFund1)
    expect(stakeAccount1Data.voter).toEqual(voteAccount)
    expect(stakeAccount1Data.withdrawer).toEqual(withdrawerAuthority)
    expect(stakeAccount1Data.staker).toEqual(stakerAuthority)
    expect(stakeAccount2Data.balanceLamports).toEqual(lamportsToFund2)
    expect(stakeAccount2Data.voter).toEqual(voteAccount)
    expect(stakeAccount2Data.withdrawer).toEqual(withdrawerAuthority)
    expect(stakeAccount2Data.staker).toEqual(stakerAuthority)

    // waiting to not getting error 0x5 of TransientState for the stake accounts
    await warpToNextEpoch(provider)

    const { instruction } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: stakeAccount2,
      destinationStakeAccount: stakeAccount1,
      settlementAccount,
      stakerAuthority,
    })
    await provider.sendIx([], instruction)

    await assertNotExist(provider, stakeAccount2)
    stakeAccount1Data = await getStakeAccount(
      program.provider,
      stakeAccount1,
      epoch,
    )
    expect(stakeAccount1Data.staker).toEqual(stakerAuthority)
    expect(stakeAccount1Data.balanceLamports).toEqual(
      lamportsToFund1 + lamportsToFund2,
    )

    settlement = await getSettlement(program, settlementAccount)
    expect(settlement.lamportsFunded).toEqual(
      maxTotalClaim + 1 * LAMPORTS_PER_SOL,
    )
  })

  it('cannot merge deactivated settlement stake into activating stake', async () => {
    const { voteAccount, validatorIdentity } = await createVoteAccount({
      provider,
    })
    await executeInitBondInstruction({
      program,
      provider,
      configAccount,
      voteAccount,
      validatorIdentity,
    })
    const maxTotalClaim = LAMPORTS_PER_SOL * 10
    const { settlementAccount } = await executeInitSettlement({
      configAccount,
      program,
      provider,
      voteAccount,
      operatorAuthority,
      maxTotalClaim,
      currentEpoch: await currentEpoch(provider),
    })
    const lamportsToFund = maxTotalClaim / 2 + 2 * LAMPORTS_PER_SOL
    const settlementStake = await createBondsFundedStakeAccountActivated(
      voteAccount,
      lamportsToFund,
    )
    const fundEpoch = await currentEpoch(provider)
    const { instruction: fundIx, splitStakeAccount } =
      await fundSettlementInstruction({
        program,
        settlementAccount,
        stakeAccount: settlementStake,
      })
    await provider.sendIx(
      [signer(splitStakeAccount), operatorAuthority],
      fundIx,
    )

    const [withdrawerAuthority] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const [stakerAuthority] = settlementStakerAuthority(
      settlementAccount,
      program.programId,
    )
    let [settlementStakeData] = await getAndCheckStakeAccount(
      provider,
      settlementStake,
      StakeStates.Delegated,
    )
    expect(settlementStakeData.Stake?.meta.authorized.staker).toEqual(
      stakerAuthority,
    )
    expect(settlementStakeData.Stake?.meta.authorized.withdrawer).toEqual(
      withdrawerAuthority,
    )
    expect(
      settlementStakeData.Stake?.stake.delegation.deactivationEpoch,
    ).toEqual(fundEpoch)

    // settlement stake fully deactivated; attacker stake delegated in the current epoch
    await warpToNextEpoch(provider)
    const { stakeAccount: attackerStake, withdrawer: attackerWithdrawer } =
      await delegatedStakeAccount({
        provider,
        voteAccountToDelegate: voteAccount,
        lamports: 2 * LAMPORTS_PER_SOL,
      })
    await authorizeStakeAccount({
      provider,
      stakeAccount: attackerStake,
      authority: attackerWithdrawer,
      staker: stakerAuthority,
      withdrawer: withdrawerAuthority,
    })
    const [attackerStakeData] = await getAndCheckStakeAccount(
      provider,
      attackerStake,
      StakeStates.Delegated,
    )
    expect(attackerStakeData.Stake?.meta.authorized.staker).toEqual(
      stakerAuthority,
    )
    expect(attackerStakeData.Stake?.meta.authorized.withdrawer).toEqual(
      withdrawerAuthority,
    )
    expect(attackerStakeData.Stake?.stake.delegation.voterPubkey).toEqual(
      voteAccount,
    )
    expect(attackerStakeData.Stake?.stake.delegation.deactivationEpoch).toEqual(
      U64_MAX,
    )

    for (const [sourceStakeAccount, destinationStakeAccount] of [
      [settlementStake, attackerStake],
      [attackerStake, settlementStake],
    ] as const) {
      const { instruction } = await mergeStakeInstruction({
        program,
        configAccount,
        sourceStakeAccount,
        destinationStakeAccount,
        settlementAccount,
        stakerAuthority,
      })
      try {
        await provider.sendIx([], instruction)
        throw new Error('failure expected; different deactivation state')
      } catch (e) {
        verifyError(
          e,
          Errors,
          6047,
          'Delegation of provided stake account mismatches',
        )
      }
    }

    ;[settlementStakeData] = await getAndCheckStakeAccount(
      provider,
      settlementStake,
      StakeStates.Delegated,
    )
    expect(settlementStakeData.Stake?.meta.authorized.staker).toEqual(
      stakerAuthority,
    )
    expect(
      settlementStakeData.Stake?.stake.delegation.deactivationEpoch,
    ).toEqual(fundEpoch)
    expect(
      (await provider.connection.getAccountInfo(settlementStake))?.lamports,
    ).toEqual(lamportsToFund)
  })

  it('cannot merge bond stake into a smaller destination', async () => {
    const { voteAccount } = await createVoteAccount({ provider })
    const small = await createBondsFundedStakeAccount({
      program,
      provider,
      configAccount,
      voteAccount,
      lamports: 2 * LAMPORTS_PER_SOL,
    })
    const large = await createBondsFundedStakeAccount({
      program,
      provider,
      configAccount,
      voteAccount,
      lamports: 5 * LAMPORTS_PER_SOL,
    })
    await warpToNextEpoch(provider)

    const { instruction: ixToSmaller } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: large,
      destinationStakeAccount: small,
    })
    try {
      await provider.sendIx([], ixToSmaller)
      throw new Error('failure expected; destination holds fewer lamports')
    } catch (e) {
      verifyError(e, Errors, 6087, 'at least as many lamports as the source')
    }
    expect((await provider.connection.getAccountInfo(large))?.lamports).toEqual(
      5 * LAMPORTS_PER_SOL,
    )
    expect((await provider.connection.getAccountInfo(small))?.lamports).toEqual(
      2 * LAMPORTS_PER_SOL,
    )

    const { instruction: ixToLarger } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: small,
      destinationStakeAccount: large,
    })
    await provider.sendIx([], ixToLarger)
    await assertNotExist(provider, small)
    expect((await provider.connection.getAccountInfo(large))?.lamports).toEqual(
      7 * LAMPORTS_PER_SOL,
    )
  })

  it('merge bond stake into a destination of equal size', async () => {
    const { voteAccount } = await createVoteAccount({ provider })
    const first = await createBondsFundedStakeAccount({
      program,
      provider,
      configAccount,
      voteAccount,
      lamports: 3 * LAMPORTS_PER_SOL,
    })
    const second = await createBondsFundedStakeAccount({
      program,
      provider,
      configAccount,
      voteAccount,
      lamports: 3 * LAMPORTS_PER_SOL,
    })
    await warpToNextEpoch(provider)

    const { instruction } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: second,
      destinationStakeAccount: first,
    })
    await provider.sendIx([], instruction)
    await assertNotExist(provider, second)
    expect((await provider.connection.getAccountInfo(first))?.lamports).toEqual(
      6 * LAMPORTS_PER_SOL,
    )
  })

  it('cannot merge settlement stake into a smaller destination', async () => {
    const { voteAccount, validatorIdentity } = await createVoteAccount({
      provider,
    })
    await executeInitBondInstruction({
      program,
      provider,
      configAccount,
      voteAccount,
      validatorIdentity,
    })
    const { settlementAccount } = await executeInitSettlement({
      configAccount,
      program,
      provider,
      voteAccount,
      operatorAuthority,
      maxTotalClaim: 10 * LAMPORTS_PER_SOL,
      currentEpoch: await currentEpoch(provider),
    })
    const [stakerAuthority] = settlementStakerAuthority(
      settlementAccount,
      program.programId,
    )
    const small = await createSettlementFundedDelegatedStake({
      program,
      provider,
      configAccount,
      settlementAccount,
      voteAccount,
      lamports: 2 * LAMPORTS_PER_SOL,
    })
    const large = await createSettlementFundedDelegatedStake({
      program,
      provider,
      configAccount,
      settlementAccount,
      voteAccount,
      lamports: 8 * LAMPORTS_PER_SOL,
    })
    await warpToNextEpoch(provider)

    const { instruction: ixToSmaller } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: large,
      destinationStakeAccount: small,
      settlementAccount,
      stakerAuthority,
    })
    try {
      await provider.sendIx([], ixToSmaller)
      throw new Error('failure expected; destination holds fewer lamports')
    } catch (e) {
      verifyError(e, Errors, 6087, 'at least as many lamports as the source')
    }
    expect((await provider.connection.getAccountInfo(large))?.lamports).toEqual(
      8 * LAMPORTS_PER_SOL,
    )

    const { instruction: ixToLarger } = await mergeStakeInstruction({
      program,
      configAccount,
      sourceStakeAccount: small,
      destinationStakeAccount: large,
      settlementAccount,
      stakerAuthority,
    })
    await provider.sendIx([], ixToLarger)
    await assertNotExist(provider, small)
    const merged = await getStakeAccount(program.provider, large)
    expect(merged.staker).toEqual(stakerAuthority)
    expect(merged.balanceLamports).toEqual(10 * LAMPORTS_PER_SOL)
  })

  async function createBondsFundedStakeAccountActivated(
    voteAccount: PublicKey,
    lamports: number,
  ): Promise<PublicKey> {
    const sa = await createBondsFundedStakeAccount({
      program,
      provider,
      voteAccount,
      lamports,
      configAccount,
    })
    await warpToNextEpoch(provider)
    return sa
  }
})
