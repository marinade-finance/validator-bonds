import { getAnchorValidatorInfo } from '@marinade.finance/anchor-common'
import { executeTxSimple, transaction } from '@marinade.finance/web3js-1x'
import { createUserAndFund, pubkey, signer } from '@marinade.finance/web3js-1x'
import { Keypair, LAMPORTS_PER_SOL } from '@solana/web3.js'

import {
  FUND_SETTLEMENT_EVENT,
  fundSettlementInstruction,
  bondsWithdrawerAuthority,
  getConfig,
  parseCpiEvents,
  assertEvent,
  getRentExemptStake,
} from '../../src'
import {
  authorizeStakeAccount,
  delegatedStakeAccount,
  retryOnEpochRewardsPeriod,
} from '../utils/staking'
import {
  executeInitBondInstruction,
  executeInitConfigInstruction,
  executeInitSettlement,
} from '../utils/testTransactions'
import { initTest, previousEpoch } from '../utils/testValidator'

import type { ValidatorBondsProgram } from '../../src'
import type { AnchorExtendedProvider } from '@marinade.finance/anchor-common'
import type { PublicKey } from '@solana/web3.js'

describe('Validator Bonds fund settlement', () => {
  let provider: AnchorExtendedProvider
  let program: ValidatorBondsProgram
  let configAccount: PublicKey
  let operatorAuthority: Keypair
  let validatorIdentity: Keypair
  let voteAccount: PublicKey
  let bondAccount: PublicKey

  beforeAll(async () => {
    ;({ provider, program } = initTest())
    ;({ validatorIdentity } = await getAnchorValidatorInfo(provider.connection))
  })

  beforeEach(async () => {
    ;({ configAccount, operatorAuthority } = await executeInitConfigInstruction(
      {
        program,
        provider,
        epochsToClaimSettlement: 3,
      },
    ))
    ;({ voteAccount, bondAccount } = await executeInitBondInstruction({
      configAccount,
      program,
      provider,
      validatorIdentity,
    }))
  })

  it('fund settlement', async () => {
    const rentCollector = Keypair.generate()
    const epoch = await previousEpoch(provider.connection)
    const { settlementAccount } = await executeInitSettlement({
      configAccount,
      program,
      provider,
      voteAccount,
      operatorAuthority,
      currentEpoch: epoch,
      rentCollector: rentCollector.publicKey,
      maxTotalClaim: 2 * LAMPORTS_PER_SOL,
    })
    const fundedAmount = 10 * LAMPORTS_PER_SOL
    const { stakeAccount, withdrawer: initWithdrawer } =
      await delegatedStakeAccount({
        provider,
        lamports: fundedAmount,
        voteAccountToDelegate: voteAccount,
      })
    // not needed to activate for this test case
    const [bondsAuth] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    await authorizeStakeAccount({
      provider,
      authority: initWithdrawer,
      stakeAccount: stakeAccount,
      withdrawer: bondsAuth,
      staker: bondsAuth,
    })

    const splitRentPayer = await createUserAndFund({
      provider,
      lamports: LAMPORTS_PER_SOL,
    })

    const tx = await transaction(provider)

    const { instruction, splitStakeAccount } = await fundSettlementInstruction({
      program,
      settlementAccount,
      stakeAccount,
      splitStakeRentPayer: splitRentPayer,
    })
    tx.add(instruction)

    const executionReturn = await retryOnEpochRewardsPeriod(() =>
      executeTxSimple(provider.connection, tx, [
        provider.wallet,
        operatorAuthority,
        signer(splitStakeAccount),
        signer(splitRentPayer),
      ]),
    )

    const rentExemptStake = await getRentExemptStake(provider)
    const minimalStakeAccountSize =
      rentExemptStake +
      (await getConfig(program, configAccount)).minimumStakeLamports.toNumber()

    const events = parseCpiEvents(program, executionReturn?.response)
    const e = assertEvent(events, FUND_SETTLEMENT_EVENT)
    expect(e.settlement).toEqual(settlementAccount)
    expect(e.bond).toEqual(bondAccount)
    expect(e.settlementEpoch).toEqual(epoch)
    expect(e.fundingAmount).toEqual(2 * LAMPORTS_PER_SOL)
    expect(e.lamportsClaimed).toEqual(0)
    expect(e.merkleNodesClaimed).toEqual(0)
    expect(e.splitRentAmount).toEqual(rentExemptStake)
    expect(e.splitRentCollector).toEqual(pubkey(splitRentPayer))
    expect(e.splitStakeAccount?.address).toEqual(pubkey(splitStakeAccount))
    expect(e.splitStakeAccount?.amount).toEqual(
      fundedAmount - 2 * LAMPORTS_PER_SOL - minimalStakeAccountSize,
    )
  })
})
