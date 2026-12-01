import assert from 'assert'

import { verifyError } from '@marinade.finance/anchor-common'
import { createUserAndFund, pubkey, signer } from '@marinade.finance/web3js-1x'
import { Keypair, LAMPORTS_PER_SOL } from '@solana/web3.js'

import { assertNotExist, currentEpoch, warpToNextEpoch } from './litesvm'
import { initLiteSvmTest } from './litesvm'
import {
  Errors,
  cancelSettlementInstruction,
  closeSettlementV2Instruction,
  configureConfigInstruction,
  fundSettlementInstruction,
  getSettlement,
  settlementAddress,
} from '../../src'
import { executeTxWithError, getRentExempt } from '../utils/helpers'
import {
  createBondsFundedStakeAccount,
  createVoteAccount,
} from '../utils/staking'
import {
  executeInitBondInstruction,
  executeInitConfigInstruction,
  executeInitSettlement,
} from '../utils/testTransactions'

import type { LiteSvmProvider } from './litesvm'
import type { ValidatorBondsProgram } from '../../src'
import type { PublicKey } from '@solana/web3.js'

describe('Validator Bonds cancel settlement', () => {
  let provider: LiteSvmProvider
  let program: ValidatorBondsProgram
  let configAccount: PublicKey
  let adminAuthority: Keypair
  let operatorAuthority: Keypair
  let validatorIdentity: Keypair
  let voteAccount: PublicKey
  let settlementAccount: PublicKey
  let settlementClaimsAccount: PublicKey
  let rentExemptSettlement: number
  let rentExemptSettlementClaims: number
  let settlementEpoch: bigint
  let rentCollector: Keypair

  beforeAll(() => {
    ;({ provider, program } = initLiteSvmTest())
  })

  beforeEach(async () => {
    ;({ configAccount, operatorAuthority, adminAuthority } =
      await executeInitConfigInstruction({
        program,
        provider,
        // big number that will not be reached in the test
        // and the close settlement will fail on that
        epochsToClaimSettlement: 1_000,
      }))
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
    await createUserAndFund({
      provider,
      lamports: LAMPORTS_PER_SOL,
      user: rentCollector,
    })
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
    rentExemptSettlement = await getRentExempt(provider, settlementAccount)
    rentExemptSettlementClaims = await getRentExempt(
      provider,
      settlementClaimsAccount,
    )
    const settlementData = await getSettlement(program, settlementAccount)
    assert(bondAccount.toBase58() === settlementData.bond.toBase58())
  })

  it('cancel settlement with operator authority', async () => {
    const { instruction } = await cancelSettlementInstruction({
      program,
      settlementAccount,
      rentCollector: rentCollector.publicKey,
      authority: operatorAuthority,
    })
    await provider.sendIx([operatorAuthority], instruction)
    await assertNotExist(provider, settlementAccount)

    const rentCollectorInfo = await provider.connection.getAccountInfo(
      rentCollector.publicKey,
    )
    assert(rentCollectorInfo !== null)
    expect(rentCollectorInfo.lamports).toEqual(
      LAMPORTS_PER_SOL + rentExemptSettlement + rentExemptSettlementClaims,
    )
  })

  it('cancel settlement with pause authority', async () => {
    const pauseAuthority = Keypair.generate()
    const { instruction: configureConfigIx } = await configureConfigInstruction(
      {
        program,
        configAccount: configAccount,
        newPauseAuthority: pauseAuthority.publicKey,
      },
    )
    await provider.sendIx([adminAuthority], configureConfigIx)

    const { instruction } = await cancelSettlementInstruction({
      program,
      settlementAccount,
      rentCollector: rentCollector.publicKey,
      authority: pauseAuthority,
    })

    await provider.sendIx([pauseAuthority], instruction)
    await assertNotExist(provider, settlementAccount)

    const rentCollectorInfo = await provider.connection.getAccountInfo(
      rentCollector.publicKey,
    )
    assert(rentCollectorInfo !== null)
    expect(rentCollectorInfo.lamports).toEqual(
      LAMPORTS_PER_SOL + rentExemptSettlement + rentExemptSettlementClaims,
    )
  })

  it('cannot cancel with wrong authority', async () => {
    const wrongAuthority = Keypair.generate()
    const { instruction } = await cancelSettlementInstruction({
      program,
      settlementAccount,
      rentCollector: rentCollector.publicKey,
      authority: wrongAuthority,
    })
    try {
      await provider.sendIx([wrongAuthority], instruction)
      throw new Error('failure; expected wrong authority')
    } catch (e) {
      verifyError(
        e,
        Errors,
        6060,
        'permitted only to operator or pause authority',
      )
    }
    expect(
      await provider.connection.getAccountInfo(settlementAccount),
    ).not.toBeNull()
  })

  it('cancel funded settlement with split', async () => {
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

    // the funded stake deactivates in the funding epoch, so its split rent is withdrawable only later
    const { instruction: ixFundingEpoch } = await cancelSettlementInstruction({
      program,
      settlementAccount,
      rentCollector: rentCollector.publicKey,
      splitRentRefundAccount: stakeAccount,
      splitRentCollector: pubkey(splitStakeRentPayer),
      authority: operatorAuthority,
    })
    await executeTxWithError(
      provider,
      '',
      'insufficient funds',
      [operatorAuthority],
      ixFundingEpoch,
    )
    expect(
      await provider.connection.getAccountInfo(settlementAccount),
    ).not.toBeNull()
    await warpToNextEpoch(provider)

    const { instruction: ixWrongStake } = await cancelSettlementInstruction({
      program,
      settlementAccount,
      rentCollector: rentCollector.publicKey,
      splitRentRefundAccount: pubkey(splitStakeAccount),
      splitRentCollector: pubkey(splitStakeRentPayer),
      authority: operatorAuthority,
    })
    try {
      await provider.sendIx([operatorAuthority], ixWrongStake)
      throw new Error('failure expected; stake not funded to the settlement')
    } catch (e) {
      verifyError(e, Errors, 6036, 'not funded under the settlement')
    }

    const stakeInfo = await provider.connection.getAccountInfo(stakeAccount)
    assert(stakeInfo !== null)
    const { instruction } = await cancelSettlementInstruction({
      program,
      settlementAccount,
      rentCollector: rentCollector.publicKey,
      splitRentRefundAccount: stakeAccount,
      splitRentCollector: pubkey(splitStakeRentPayer),
      authority: operatorAuthority,
    })
    await provider.sendIx([operatorAuthority], instruction)
    await assertNotExist(provider, settlementAccount)
    expect(
      (await provider.connection.getAccountInfo(pubkey(splitStakeRentPayer)))
        ?.lamports,
    ).toEqual(LAMPORTS_PER_SOL)
    expect(
      (await provider.connection.getAccountInfo(stakeAccount))?.lamports,
    ).toEqual(stakeInfo.lamports - splitRentAmount.toNumber())
  })

  async function fundWithSplit(settlement: PublicKey) {
    const settlementData = await getSettlement(program, settlement)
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
    const { instruction, splitStakeAccount } = await fundSettlementInstruction({
      program,
      settlementAccount: settlement,
      stakeAccount,
      splitStakeRentPayer,
    })
    await provider.sendIx(
      [
        signer(splitStakeRentPayer),
        signer(splitStakeAccount),
        operatorAuthority,
      ],
      instruction,
    )
    const { splitRentAmount, splitRentCollector } = await getSettlement(
      program,
      settlement,
    )
    expect(splitRentAmount.toNumber()).toBeGreaterThan(0)
    assert(splitRentCollector !== null)
    await warpToNextEpoch(provider)
    return { stakeAccount, splitRentAmount: splitRentAmount.toNumber() }
  }

  async function lamportsOf(account: PublicKey): Promise<number> {
    return (await provider.connection.getAccountInfo(account))?.lamports ?? 0
  }

  it.each(['operator', 'pause'])(
    '%s authority names the rent recipients on cancel',
    async signerRole => {
      let authority = operatorAuthority
      if (signerRole === 'pause') {
        authority = Keypair.generate()
        const { instruction: configureConfigIx } =
          await configureConfigInstruction({
            program,
            configAccount,
            newPauseAuthority: authority.publicKey,
          })
        await provider.sendIx([adminAuthority], configureConfigIx)
      }
      const { stakeAccount, splitRentAmount } =
        await fundWithSplit(settlementAccount)
      const storedSplitCollector = (
        await getSettlement(program, settlementAccount)
      ).splitRentCollector!
      const storedRentBefore = await lamportsOf(rentCollector.publicKey)
      const storedSplitBefore = await lamportsOf(storedSplitCollector)
      const namedRent = Keypair.generate().publicKey
      const namedSplit = Keypair.generate().publicKey

      const { instruction } = await cancelSettlementInstruction({
        program,
        settlementAccount,
        rentCollector: namedRent,
        splitRentRefundAccount: stakeAccount,
        splitRentCollector: namedSplit,
        authority,
      })
      await provider.sendIx([authority], instruction)
      await assertNotExist(provider, settlementAccount)
      expect(await lamportsOf(namedRent)).toEqual(
        rentExemptSettlement + rentExemptSettlementClaims,
      )
      expect(await lamportsOf(namedSplit)).toEqual(splitRentAmount)
      expect(await lamportsOf(rentCollector.publicKey)).toEqual(
        storedRentBefore,
      )
      expect(await lamportsOf(storedSplitCollector)).toEqual(storedSplitBefore)
    },
  )

  it('cancel pays rent elsewhere when the stored collector is the settlement itself', async () => {
    const { bond: bondAccount } = await getSettlement(
      program,
      settlementAccount,
    )
    const merkleRoot = Buffer.alloc(32, 9)
    const [selfAddress] = settlementAddress(
      bondAccount,
      merkleRoot,
      settlementEpoch,
      program.programId,
    )
    await executeInitSettlement({
      configAccount,
      program,
      provider,
      voteAccount,
      operatorAuthority,
      currentEpoch: settlementEpoch,
      rentCollector: selfAddress,
      merkleRoot,
    })
    const { instruction: ixStored } = await cancelSettlementInstruction({
      program,
      settlementAccount: selfAddress,
      authority: operatorAuthority,
    })
    await executeTxWithError(
      provider,
      '',
      'custom program error: 0x7db',
      [operatorAuthority],
      ixStored,
    )
    const namedRent = Keypair.generate().publicKey
    const { instruction } = await cancelSettlementInstruction({
      program,
      settlementAccount: selfAddress,
      rentCollector: namedRent,
      authority: operatorAuthority,
    })
    await provider.sendIx([operatorAuthority], instruction)
    await assertNotExist(provider, selfAddress)
    expect(await lamportsOf(namedRent)).toBeGreaterThan(0)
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
      verifyError(e, Errors, 6022, 'has not expired yet')
    }
  })
})
