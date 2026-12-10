import assert from 'assert'

import { extendJestWithShellMatchers } from '@marinade.finance/jest-shell-matcher'
import {
  bondsWithdrawerAuthority,
  findStakeAccounts,
  getBond,
  getRentExemptStake,
} from '@marinade.finance/validator-bonds-sdk'
import {
  initTest,
  getAnchorWalletPath,
} from '@marinade.finance/validator-bonds-sdk/__tests__/utils/testValidator'
import {
  createVoteAccount,
  retryOnEpochRewardsPeriod,
} from '@marinade.finance/validator-bonds-sdk/dist/__tests__/utils/staking'
import {
  executeInitBondInstruction,
  executeInitConfigInstruction,
} from '@marinade.finance/validator-bonds-sdk/dist/__tests__/utils/testTransactions'
import {
  createTempFileKeypair,
  createUserAndFund,
  getStakeAccount,
  waitForNextEpoch,
} from '@marinade.finance/web3js-1x'
import { LAMPORTS_PER_SOL } from '@solana/web3.js'
import { PublicKey } from '@solana/web3.js'

import type { AnchorExtendedProvider } from '@marinade.finance/anchor-common'
import type { ValidatorBondsProgram } from '@marinade.finance/validator-bonds-sdk'
import type { Keypair } from '@solana/web3.js'

describe('Fund bond account with SOL using CLI', () => {
  let provider: AnchorExtendedProvider
  let program: ValidatorBondsProgram
  let configAccount: PublicKey
  let bondAccount: PublicKey
  let voteAccount: PublicKey
  let validatorIdentity: Keypair
  let fromKeypair: Keypair
  let fromPath: string
  let fromCleanup: () => Promise<void>

  beforeAll(() => {
    extendJestWithShellMatchers()
    ;({ provider, program } = initTest())
  })

  beforeEach(async () => {
    ;({
      path: fromPath,
      keypair: fromKeypair,
      cleanup: fromCleanup,
    } = await createTempFileKeypair())
    ;({ configAccount } = await executeInitConfigInstruction({
      program,
      provider,
      epochsToClaimSettlement: 1,
      withdrawLockupEpochs: 2,
    }))
    assert((await provider.connection.getAccountInfo(configAccount)) != null)
    ;({ voteAccount, validatorIdentity } = await createVoteAccount({
      provider,
    }))
    ;({ bondAccount } = await executeInitBondInstruction({
      program,
      provider,
      configAccount,
      voteAccount,
      validatorIdentity,
      cpmpe: 1,
    }))
  })

  afterEach(async () => {
    await fromCleanup()
  })

  it('fund bond account with sol', async () => {
    const baseLamports = LAMPORTS_PER_SOL * 22
    const fundBondSols = 5
    await createUserAndFund({
      provider,
      user: fromKeypair.publicKey,
      lamports: baseLamports,
    })
    await retryOnEpochRewardsPeriod(() =>
      expect([
        'pnpm',
        [
          'cli',
          '--keypair',
          getAnchorWalletPath(),
          '-u',
          provider.connection.rpcEndpoint,
          '--program-id',
          program.programId.toBase58(),
          'fund-bond-sol',
          bondAccount.toBase58(),
          '--config',
          configAccount.toBase58(),
          '--amount',
          fundBondSols,
          '--from',
          fromPath,
          '--verbose',
        ],
      ]).toHaveMatchingSpawnOutput({
        code: 0,
        stdout: /successfully funded with amount/,
      }),
    )
    const userAccount = await provider.connection.getAccountInfo(
      fromKeypair.publicKey,
    )
    expect(userAccount?.lamports).toEqual(
      baseLamports - fundBondSols * LAMPORTS_PER_SOL,
    )

    const [bondWithdrawer] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const stakeAccounts = await findStakeAccounts({
      connection: provider,
      staker: bondWithdrawer,
    })
    expect(stakeAccounts.length).toEqual(1)
    const stakeAccount = await getStakeAccount(
      provider,
      stakeAccounts[0]?.publicKey || PublicKey.default,
    )
    expect(stakeAccount.balanceLamports).toEqual(
      fundBondSols * LAMPORTS_PER_SOL,
    )
    expect(stakeAccount.stakedLamports).toEqual(
      fundBondSols * LAMPORTS_PER_SOL - (await getRentExemptStake(provider)),
    )
    const bondAccountData = await getBond(program, bondAccount)
    expect(stakeAccount.voter).toEqual(bondAccountData.voteAccount)
    expect(stakeAccount.staker).toEqual(bondWithdrawer)
    expect(stakeAccount.withdrawer).toEqual(bondWithdrawer)
    expect(stakeAccount.activationEpoch).toEqual(
      (await provider.connection.getEpochInfo()).epoch,
    )
    await waitForNextEpoch(program.provider, 15)

    const fundBondSolsSecond = 2.22
    await retryOnEpochRewardsPeriod(() =>
      expect([
        'pnpm',
        [
          'cli',
          '--keypair',
          getAnchorWalletPath(),
          '-u',
          provider.connection.rpcEndpoint,
          '--program-id',
          program.programId.toBase58(),
          'fund-bond-sol',
          bondAccountData.voteAccount.toBase58(),
          '--config',
          configAccount.toBase58(),
          '--amount',
          fundBondSolsSecond,
          '--from',
          fromPath,
          '--verbose',
        ],
      ]).toHaveMatchingSpawnOutput({
        code: 0,
        stdout: /successfully funded with amount/,
      }),
    )

    const userAccountAfter = await provider.connection.getAccountInfo(
      fromKeypair.publicKey,
    )
    expect(userAccountAfter?.lamports).toEqual(
      baseLamports - (fundBondSols + fundBondSolsSecond) * LAMPORTS_PER_SOL,
    )
    const stakeAccountsSecond = await findStakeAccounts({
      connection: provider,
      staker: bondWithdrawer,
    })
    expect(stakeAccountsSecond.length).toEqual(2)
  })

  it('refuses to fund a bond of another config', async () => {
    const { configAccount: otherConfig } = await executeInitConfigInstruction({
      program,
      provider,
    })
    const { bondAccount: otherBond } = await executeInitBondInstruction({
      program,
      provider,
      configAccount: otherConfig,
      voteAccount,
      validatorIdentity,
    })
    const baseLamports = LAMPORTS_PER_SOL * 22
    await createUserAndFund({
      provider,
      user: fromKeypair.publicKey,
      lamports: baseLamports,
    })

    await expect([
      'pnpm',
      [
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'fund-bond-sol',
        otherBond.toBase58(),
        '--config',
        configAccount.toBase58(),
        '--amount',
        5,
        '--from',
        fromPath,
      ],
    ]).toHaveMatchingSpawnOutput({
      code: 200,
      stdout: new RegExp(`--config ${otherConfig.toBase58()}`),
    })

    expect(
      (await provider.connection.getAccountInfo(fromKeypair.publicKey))
        ?.lamports,
    ).toEqual(baseLamports)
  })
})
