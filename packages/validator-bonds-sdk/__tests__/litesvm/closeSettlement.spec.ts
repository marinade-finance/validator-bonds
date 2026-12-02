import assert from 'assert'

import { verifyError } from '@marinade.finance/anchor-common'
import {
  createUserAndFund,
  pubkey,
  signer,
  U64_MAX,
} from '@marinade.finance/web3js-1x'
import {
  Keypair,
  LAMPORTS_PER_SOL,
  StakeProgram,
  SystemProgram,
} from '@solana/web3.js'
import BN from 'bn.js'

import {
  assertNotExist,
  currentEpoch,
  warpOffsetEpoch,
  warpToNextEpoch,
} from './litesvm'
import { initLiteSvmTest } from './litesvm'
import {
  Errors,
  closeSettlementV2Instruction,
  fundSettlementInstruction,
  getConfig,
  getRentExemptStake,
  minimalSizeStakeAccount,
  getSettlement,
  pickSplitRentRefundAccount,
} from '../../src'
import { getRentExempt } from '../utils/helpers'
import {
  createBondsFundedStakeAccount,
  createSettlementFundedDelegatedStake,
  createVoteAccount,
} from '../utils/staking'
import {
  executeInitBondInstruction,
  executeInitConfigInstruction,
  executeInitSettlement,
} from '../utils/testTransactions'

import type { LiteSvmProvider } from './litesvm'
import type {
  Config,
  StakeAccountParsed,
  ValidatorBondsProgram,
} from '../../src'
import type { ProgramAccountInfo } from '@marinade.finance/web3js-1x'
import type { PublicKey } from '@solana/web3.js'

describe('Validator Bonds close settlement', () => {
  const epochsToClaimSettlement = 1
  let provider: LiteSvmProvider
  let program: ValidatorBondsProgram
  let configAccount: PublicKey
  let config: Config
  let operatorAuthority: Keypair
  let validatorIdentity: Keypair
  let voteAccount: PublicKey
  let settlementAccount: PublicKey
  let settlementClaimsAccount: PublicKey
  let settlementEpoch: bigint
  let rentCollector: Keypair

  beforeAll(() => {
    ;({ provider, program } = initLiteSvmTest())
  })

  beforeEach(async () => {
    ;({ configAccount, operatorAuthority } = await executeInitConfigInstruction(
      {
        program,
        provider,
        epochsToClaimSettlement,
      },
    ))
    config = await getConfig(program, configAccount)
    ;({ voteAccount, validatorIdentity } = await createVoteAccount({
      provider,
    }))
    const { bondAccount } = await executeInitBondInstruction({
      program,
      provider,
      configAccount,
      voteAccount,
      validatorIdentity,
    })
    settlementEpoch = await currentEpoch(provider)
    rentCollector = Keypair.generate()
    ;({ settlementAccount, settlementClaimsAccount } =
      await executeInitSettlement({
        configAccount,
        program,
        provider,
        voteAccount,
        operatorAuthority,
        currentEpoch: settlementEpoch,
        rentCollector: rentCollector.publicKey,
      }))
    const settlementData = await getSettlement(program, settlementAccount)
    assert(bondAccount.toBase58() === settlementData.bond.toBase58())
  })

  it('close settlement', async () => {
    await createUserAndFund({
      provider,
      lamports: LAMPORTS_PER_SOL,
      user: rentCollector,
    })
    let rentCollectorInfo = await provider.connection.getAccountInfo(
      rentCollector.publicKey,
    )
    assert(rentCollectorInfo !== null)
    expect(rentCollectorInfo.lamports).toEqual(LAMPORTS_PER_SOL)
    const rentExemptSettlement = await getRentExempt(
      provider,
      settlementAccount,
    )
    const rentExemptSettlementClaims = await getRentExempt(
      provider,
      settlementClaimsAccount,
    )

    const { instruction } = await closeSettlementV2Instruction({
      program,
      settlementAccount,
      rentCollector: rentCollector.publicKey,
    })

    await warpToBeClosable()
    await provider.sendIx([], instruction)
    await assertNotExist(provider, settlementAccount)

    rentCollectorInfo = await provider.connection.getAccountInfo(
      rentCollector.publicKey,
    )
    expect(rentCollectorInfo).not.toBeNull()
    assert(rentCollectorInfo !== null)
    expect(rentCollectorInfo.lamports).toEqual(
      LAMPORTS_PER_SOL + rentExemptSettlement + rentExemptSettlementClaims,
    )
  })

  it('cannot close settlement when permitted rent collector does not match', async () => {
    const rentCollectorTest = await createUserAndFund({
      provider,
      lamports: LAMPORTS_PER_SOL,
    })
    expect(pubkey(rentCollectorTest)).not.toEqual(rentCollector.publicKey)
    const { instruction } = await closeSettlementV2Instruction({
      program,
      settlementAccount,
      rentCollector: pubkey(rentCollectorTest),
    })

    await warpToBeClosable()
    try {
      await provider.sendIx([], instruction)
    } catch (e) {
      verifyError(e, Errors, 6043, 'does not match permitted rent collector')
    }
  })

  it('cannot close settlement when not expired', async () => {
    const { instruction } = await closeSettlementV2Instruction({
      program,
      settlementAccount,
    })
    try {
      await provider.sendIx([], instruction)
      throw new Error('failure expected; settlement has not expired yet')
    } catch (e) {
      verifyError(e, Errors, 6022, 'Settlement has not expired yet')
    }
  })

  it('close funded settlement with split', async () => {
    const settlementData = await getSettlement(program, settlementAccount)
    const lamportsToFund =
      settlementData.maxTotalClaim.toNumber() + 6 * LAMPORTS_PER_SOL
    const stakeAccount = await createBondsFundedStakeAccount({
      program,
      provider,
      configAccount,
      voteAccount,
      lamports: lamportsToFund,
    })
    await warpToNextEpoch(provider) // activate stake account

    const splitStakeRentPayer = await createUserAndFund({
      provider,
      lamports: LAMPORTS_PER_SOL,
    })
    const { instruction: fundIx, splitStakeAccount } =
      await fundSettlementInstruction({
        program,
        settlementAccount,
        stakeAccount,
        splitStakeRentPayer,
      })
    await provider.sendIx(
      [
        signer(splitStakeRentPayer),
        signer(splitStakeAccount),
        operatorAuthority,
      ],
      fundIx,
    )

    const rentExemptStake = await getRentExemptStake(provider)
    expect(
      (await provider.connection.getAccountInfo(pubkey(splitStakeRentPayer)))
        ?.lamports,
    ).toEqual(LAMPORTS_PER_SOL - rentExemptStake)
    expect(
      (await provider.connection.getAccountInfo(stakeAccount))?.lamports,
    ).toEqual(
      settlementData.maxTotalClaim.toNumber() +
        minimalSizeStakeAccount(config.minimumStakeLamports).toNumber() +
        rentExemptStake, // returning rent exempt for split stake account
    )

    const { instruction } = await closeSettlementV2Instruction({
      program,
      settlementAccount,
      splitRentRefundAccount: rentCollector.publicKey,
    })
    try {
      await provider.sendIx([], instruction)
      throw new Error('error expected; settlement has not expired yet')
    } catch (e) {
      verifyError(e, Errors, 6022, 'has not expired yet')
    }

    await warpToBeClosable()
    try {
      await provider.sendIx([], instruction)
      throw new Error('error expected; wrong split stake account')
    } catch (e) {
      verifyError(e, Errors, 6006, 'not owned by the stake account')
    }

    const { instruction: ixWrongStake } = await closeSettlementV2Instruction({
      program,
      settlementAccount,
      splitRentRefundAccount: pubkey(splitStakeAccount),
    })
    try {
      await provider.sendIx([], ixWrongStake)
      throw new Error('error expected; stake not funded to the settlement')
    } catch (e) {
      verifyError(e, Errors, 6036, 'not funded under the settlement')
    }

    const { instruction: ixWrongCollector } =
      await closeSettlementV2Instruction({
        program,
        settlementAccount,
        splitRentRefundAccount: pubkey(stakeAccount),
        splitRentCollector: provider.walletPubkey,
      })
    try {
      await provider.sendIx([], ixWrongCollector)
      throw new Error('error expected; wrong rent collector')
    } catch (e) {
      verifyError(e, Errors, 6043, 'does not match permitted rent collector')
    }

    const { instruction: ixOk } = await closeSettlementV2Instruction({
      program,
      settlementAccount,
      splitRentRefundAccount: pubkey(stakeAccount),
      splitRentCollector: pubkey(splitStakeRentPayer),
    })
    await provider.sendIx([], ixOk)

    expect(
      (await provider.connection.getAccountInfo(pubkey(splitStakeRentPayer)))
        ?.lamports,
    ).toEqual(LAMPORTS_PER_SOL)
    expect(
      (await provider.connection.getAccountInfo(stakeAccount))?.lamports,
    ).toEqual(
      settlementData.maxTotalClaim.toNumber() +
        minimalSizeStakeAccount(config.minimumStakeLamports).toNumber(),
    )
  })

  it('cannot close settlement with refund stake funded to another settlement', async () => {
    const settlementData = await getSettlement(program, settlementAccount)
    const stakeAccount = await createBondsFundedStakeAccount({
      program,
      provider,
      configAccount,
      voteAccount,
      lamports: settlementData.maxTotalClaim.toNumber() + 6 * LAMPORTS_PER_SOL,
    })
    await warpToNextEpoch(provider)
    const splitStakeRentPayer = await createUserAndFund({
      provider,
      lamports: LAMPORTS_PER_SOL,
    })
    const { instruction: fundIx, splitStakeAccount } =
      await fundSettlementInstruction({
        program,
        settlementAccount,
        stakeAccount,
        splitStakeRentPayer,
      })
    await provider.sendIx(
      [
        signer(splitStakeRentPayer),
        signer(splitStakeAccount),
        operatorAuthority,
      ],
      fundIx,
    )
    const { splitRentAmount } = await getSettlement(program, settlementAccount)
    expect(splitRentAmount.toNumber()).toBeGreaterThan(0)

    const { settlementAccount: otherSettlement } = await executeInitSettlement({
      configAccount,
      program,
      provider,
      voteAccount,
      operatorAuthority,
      currentEpoch: settlementEpoch,
    })
    const otherStake = await createSettlementFundedDelegatedStake({
      program,
      provider,
      configAccount,
      settlementAccount: otherSettlement,
      voteAccount,
      lamports: 2 * LAMPORTS_PER_SOL,
    })
    await provider.sendIx(
      [],
      SystemProgram.transfer({
        fromPubkey: provider.walletPubkey,
        toPubkey: otherStake,
        lamports: splitRentAmount.toNumber(),
      }),
    )
    const otherStakeLamports = (
      await provider.connection.getAccountInfo(otherStake)
    )?.lamports
    const payerLamports = (
      await provider.connection.getAccountInfo(pubkey(splitStakeRentPayer))
    )?.lamports

    await warpToBeClosable()
    const { instruction } = await closeSettlementV2Instruction({
      program,
      settlementAccount,
      splitRentRefundAccount: otherStake,
      splitRentCollector: pubkey(splitStakeRentPayer),
    })
    try {
      await provider.sendIx([], instruction)
      throw new Error(
        'error expected; refund stake funded to another settlement',
      )
    } catch (e) {
      verifyError(e, Errors, 6036, 'not funded under the settlement')
    }
    expect(
      (await provider.connection.getAccountInfo(otherStake))?.lamports,
    ).toEqual(otherStakeLamports)
    expect(
      (await provider.connection.getAccountInfo(pubkey(splitStakeRentPayer)))
        ?.lamports,
    ).toEqual(payerLamports)
  })

  it('default refund pick prefers unlocked deactivated stake, then the largest', () => {
    const currentEpochNumber = 500
    const parsed = (
      deactivationEpoch: BN,
      balance: number,
      isLockedUp = false,
    ): ProgramAccountInfo<StakeAccountParsed> => ({
      publicKey: Keypair.generate().publicKey,
      account: {
        data: {
          deactivationEpoch,
          balanceLamports: new BN(balance),
          isLockedUp,
          isCoolingDown: !deactivationEpoch.eq(U64_MAX),
        } as StakeAccountParsed,
        executable: false,
        lamports: balance,
        owner: StakeProgram.programId,
      },
    })
    const deactivatedAt = new BN(currentEpochNumber - 3)
    const funded = parsed(deactivatedAt, 2 * LAMPORTS_PER_SOL)
    const largerFunded = parsed(deactivatedAt, 3 * LAMPORTS_PER_SOL)
    const active = parsed(U64_MAX, 100 * LAMPORTS_PER_SOL)
    const deactivating = parsed(
      new BN(currentEpochNumber),
      90 * LAMPORTS_PER_SOL,
    )
    const locked = parsed(deactivatedAt, 100 * LAMPORTS_PER_SOL, true)

    expect(
      pickSplitRentRefundAccount(
        [active, locked, funded, deactivating, largerFunded],
        currentEpochNumber,
      ),
    ).toEqual(largerFunded.publicKey)
    expect(
      pickSplitRentRefundAccount([active, deactivating], currentEpochNumber),
    ).toEqual(active.publicKey)
    expect(
      pickSplitRentRefundAccount([active, funded], currentEpochNumber),
    ).toEqual(funded.publicKey)
    expect(
      pickSplitRentRefundAccount([locked], currentEpochNumber),
    ).toBeUndefined()
  })

  async function warpToBeClosable() {
    await warpOffsetEpoch(provider, epochsToClaimSettlement + 1)
  }
})
