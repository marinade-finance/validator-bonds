import { verifyError } from '@marinade.finance/anchor-common'
import { createUserAndFund, pubkey, signer } from '@marinade.finance/web3js-1x'
import { Keypair, LAMPORTS_PER_SOL } from '@solana/web3.js'

import { warpToEpoch } from './litesvm'
import { initLiteSvmTest } from './litesvm'
import {
  Errors,
  getBond,
  getWithdrawRequest,
  initWithdrawRequestInstruction,
  withdrawRequestAddress,
} from '../../src'
import { getSecureRandomInt } from '../utils/helpers'
import {
  CLOSED_VOTE_VARIANTS,
  createVoteAccount,
  setVoteAccountVariant,
} from '../utils/staking'
import {
  executeInitBondInstruction,
  executeInitConfigInstruction,
  executeInitWithdrawRequestInstruction,
} from '../utils/testTransactions'

import type { LiteSvmProvider } from './litesvm'
import type { Bond, ValidatorBondsProgram } from '../../src'
import type { ProgramAccount } from '@coral-xyz/anchor'
import type { PublicKey } from '@solana/web3.js'

describe('Validator Bonds init withdraw request', () => {
  let provider: LiteSvmProvider
  let program: ValidatorBondsProgram
  let configAccount: PublicKey
  let bond: ProgramAccount<Bond>
  let bondAuthority: Keypair
  let validatorIdentity: Keypair
  let voteKeypair: Keypair
  let authorizedWithdrawer: Keypair
  let startUpEpoch: number

  beforeAll(() => {
    ;({ provider, program } = initLiteSvmTest())
    const startUpEpochPlus = getSecureRandomInt(100, 200)
    const currentEpoch = Number(provider.getClock().epoch)
    startUpEpoch = currentEpoch + startUpEpochPlus
    warpToEpoch(provider, startUpEpoch)
  })

  beforeEach(async () => {
    ;({ configAccount } = await executeInitConfigInstruction({
      program,
      provider,
    }))
    voteKeypair = Keypair.generate()
    const {
      voteAccount,
      validatorIdentity: nodeIdentity,
      authorizedWithdrawer: withdrawer,
    } = await createVoteAccount({ provider, voteAccount: voteKeypair })
    validatorIdentity = nodeIdentity
    authorizedWithdrawer = withdrawer
    bondAuthority = Keypair.generate()
    const { bondAccount } = await executeInitBondInstruction({
      program,
      provider,
      configAccount,
      bondAuthority,
      voteAccount,
      validatorIdentity,
    })
    bond = {
      publicKey: bondAccount,
      account: await getBond(program, bondAccount),
    }
  })

  it('cannot init withdraw request with wrong authority', async () => {
    try {
      const randomAuthority = Keypair.generate()
      const { instruction } = await initWithdrawRequestInstruction({
        program,
        bondAccount: bond.publicKey,
        authority: randomAuthority,
        amount: LAMPORTS_PER_SOL,
      })
      await provider.sendIx([signer(randomAuthority)], instruction)
      throw new Error('failure; expected wrong authority')
    } catch (e) {
      verifyError(e, Errors, 6002, 'Invalid authority')
    }
  })

  it('init withdraw request bond authority', async () => {
    const { instruction, withdrawRequestAccount } =
      await initWithdrawRequestInstruction({
        program,
        bondAccount: bond.publicKey,
        authority: bondAuthority,
        amount: LAMPORTS_PER_SOL,
      })
    await provider.sendIx([signer(bondAuthority)], instruction)

    const [withdrawRequestAddr, bump] = withdrawRequestAddress(
      bond.publicKey,
      program.programId,
    )
    const epoch = Number(provider.getClock().epoch)

    expect(withdrawRequestAccount).toEqual(withdrawRequestAddr)
    const withdrawRequestData = await getWithdrawRequest(
      program,
      withdrawRequestAccount,
    )
    expect(withdrawRequestData.bond).toEqual(bond.publicKey)
    expect(withdrawRequestData.bump).toEqual(bump)
    expect(withdrawRequestData.epoch).toEqual(epoch)
    expect(withdrawRequestData.requestedAmount).toEqual(LAMPORTS_PER_SOL)
    expect(withdrawRequestData.voteAccount).toEqual(bond.account.voteAccount)
    expect(withdrawRequestData.withdrawnAmount).toEqual(0)

    const withdrawRequestAccountInfo = await provider.connection.getAccountInfo(
      withdrawRequestAccount,
    )
    console.log(
      'withdraw request account length',
      withdrawRequestAccountInfo?.data.byteLength,
    )
    // not account change size expected
    expect(withdrawRequestAccountInfo?.data.byteLength).toEqual(192)
  })

  it('init withdraw request withdrawer validator identity authority', async () => {
    const rentWallet = await createUserAndFund({
      provider,
      lamports: LAMPORTS_PER_SOL,
    })

    const { instruction, withdrawRequestAccount } =
      await initWithdrawRequestInstruction({
        program,
        bondAccount: bond.publicKey,
        authority: validatorIdentity,
        amount: 123,
        rentPayer: pubkey(rentWallet),
      })
    await provider.sendIx([validatorIdentity, signer(rentWallet)], instruction)

    const rentWalletInfo = await provider.connection.getAccountInfo(
      pubkey(rentWallet),
    )
    const withdrawRequestInfo = await provider.connection.getAccountInfo(
      withdrawRequestAccount,
    )
    if (withdrawRequestInfo === null) {
      throw new Error(
        `Withdraw request account ${withdrawRequestAccount.toBase58()} not found`,
      )
    }
    const rentExempt =
      await provider.connection.getMinimumBalanceForRentExemption(
        withdrawRequestInfo.data.length,
      )
    expect(rentWalletInfo!.lamports).toEqual(LAMPORTS_PER_SOL - rentExempt)

    const withdrawRequestData = await getWithdrawRequest(
      program,
      withdrawRequestAccount,
    )
    expect(withdrawRequestData.bond).toEqual(bond.publicKey)
    expect(withdrawRequestData.requestedAmount).toEqual(123)
    expect(withdrawRequestData.voteAccount).toEqual(bond.account.voteAccount)
    expect(withdrawRequestData.withdrawnAmount).toEqual(0)
  })

  it('cannot init new withdraw request if there is one already', async () => {
    const { withdrawRequestAccount } =
      await executeInitWithdrawRequestInstruction({
        program,
        provider,
        bondAccount: bond.publicKey,
        validatorIdentity,
      })
    const [withdrawRequestAddr] = withdrawRequestAddress(
      bond.publicKey,
      program.programId,
    )
    expect(withdrawRequestAccount).toEqual(withdrawRequestAddr)

    try {
      const { instruction } = await initWithdrawRequestInstruction({
        program,
        bondAccount: bond.publicKey,
        authority: validatorIdentity,
        amount: 123,
      })
      await provider.sendIx([validatorIdentity], instruction)
      throw new Error('failure; expected withdraw request already exists')
    } catch (e) {
      if (!(e as Error).message.includes('custom program error: 0x0')) {
        console.error(
          'Expected existence of the init withdraw request account ' +
            `${withdrawRequestAccount.toBase58()} and only one withdraw request per bond account may exist`,
        )
        throw e
      }
    }
  })

  it.each(CLOSED_VOTE_VARIANTS)(
    'init withdraw request with %s vote account',
    async variant => {
      await setVoteAccountVariant({
        provider,
        voteAccount: voteKeypair,
        authorizedWithdrawer,
        variant,
      })
      const { instruction: identityIx } = await initWithdrawRequestInstruction({
        program,
        bondAccount: bond.publicKey,
        authority: validatorIdentity,
        amount: LAMPORTS_PER_SOL,
      })
      try {
        await provider.sendIx([validatorIdentity], identityIx)
        throw new Error('failure; expected wrong authority')
      } catch (e) {
        verifyError(e, Errors, 6002, 'Invalid authority')
      }

      const { instruction, withdrawRequestAccount } =
        await initWithdrawRequestInstruction({
          program,
          bondAccount: bond.publicKey,
          authority: bondAuthority,
          amount: LAMPORTS_PER_SOL,
        })
      await provider.sendIx([signer(bondAuthority)], instruction)
      const withdrawRequestData = await getWithdrawRequest(
        program,
        withdrawRequestAccount,
      )
      expect(withdrawRequestData.bond).toEqual(bond.publicKey)
      expect(withdrawRequestData.requestedAmount).toEqual(LAMPORTS_PER_SOL)
    },
  )
})
