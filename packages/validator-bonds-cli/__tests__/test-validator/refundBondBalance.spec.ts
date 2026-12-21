import assert from 'assert'

import { extendJestWithShellMatchers } from '@marinade.finance/jest-shell-matcher'
import {
  bondsWithdrawerAuthority,
  findStakeAccounts,
  getStakeAccount,
} from '@marinade.finance/validator-bonds-sdk'
import {
  initTest,
  getAnchorWalletPath,
} from '@marinade.finance/validator-bonds-sdk/__tests__/utils/testValidator'
import {
  authorizeStakeAccount,
  createBondsFundedStakeAccount,
  createDelegatedStakeAccount,
  createVoteAccount,
  delegatedStakeAccount,
  retryOnEpochRewardsPeriod,
} from '@marinade.finance/validator-bonds-sdk/dist/__tests__/utils/staking'
import {
  executeInitBondInstruction,
  executeInitConfigInstruction,
} from '@marinade.finance/validator-bonds-sdk/dist/__tests__/utils/testTransactions'
import {
  createTempFileKeypair,
  createUserAndFund,
} from '@marinade.finance/web3js-1x'
import { Keypair, LAMPORTS_PER_SOL, SystemProgram } from '@solana/web3.js'

import type { AnchorExtendedProvider } from '@marinade.finance/anchor-common'
import type { ValidatorBondsProgram } from '@marinade.finance/validator-bonds-sdk'
import type { PublicKey } from '@solana/web3.js'

describe('Refund bond balance using CLI', () => {
  let provider: AnchorExtendedProvider
  let program: ValidatorBondsProgram
  let configAccount: PublicKey
  let bondAccount: PublicKey
  let voteAccount: PublicKey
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
    const { voteAccount: voteAccountAddress, validatorIdentity } =
      await createVoteAccount({ provider })
    voteAccount = voteAccountAddress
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

  async function transferToBond(lamports: number) {
    const transferIx = SystemProgram.transfer({
      fromPubkey: provider.walletPubkey,
      toPubkey: bondAccount,
      lamports,
    })
    await provider.sendIx([], transferIx)
  }

  async function bondRentExempt(): Promise<number> {
    const bondInfo = await provider.connection.getAccountInfo(bondAccount)
    assert(bondInfo != null)
    return await provider.connection.getMinimumBalanceForRentExemption(
      bondInfo.data.length,
    )
  }

  it('refund bond balance', async () => {
    const baseLamports = LAMPORTS_PER_SOL * 22
    const fundBondSols = 5
    const excessLamports = 1.5 * LAMPORTS_PER_SOL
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

    await transferToBond(excessLamports)
    const rentExempt = await bondRentExempt()
    expect(
      (await provider.connection.getAccountInfo(bondAccount))?.lamports,
    ).toEqual(rentExempt + excessLamports)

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
          'refund-bond-balance',
          bondAccount.toBase58(),
          '--verbose',
        ],
      ]).toHaveMatchingSpawnOutput({
        code: 0,
        stdout: /successfully refunded to stake account/,
      }),
    )

    expect(
      (await provider.connection.getAccountInfo(bondAccount))?.lamports,
    ).toEqual(rentExempt)
    const [bondWithdrawer] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    const stakeAccounts = (
      await findStakeAccounts({
        connection: provider,
        staker: bondWithdrawer,
      })
    ).filter(
      s =>
        s.account.data.voter !== null &&
        s.account.data.voter.equals(voteAccount),
    )
    expect(stakeAccounts.length).toEqual(1)
    expect(stakeAccounts[0]?.account.lamports).toEqual(
      fundBondSols * LAMPORTS_PER_SOL + excessLamports,
    )
  })

  it('refund bond balance to explicit stake account', async () => {
    const smallerStakeLamports = 2 * LAMPORTS_PER_SOL
    const biggerStakeLamports = 4 * LAMPORTS_PER_SOL
    const excessLamports = LAMPORTS_PER_SOL
    await createBondsFundedStakeAccount({
      program,
      provider,
      configAccount,
      lamports: smallerStakeLamports,
      voteAccount,
    })
    const biggerStakeAccount = await createBondsFundedStakeAccount({
      program,
      provider,
      configAccount,
      lamports: biggerStakeLamports,
      voteAccount,
    })
    await transferToBond(excessLamports)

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
          'refund-bond-balance',
          bondAccount.toBase58(),
          '--stake-account',
          biggerStakeAccount.toBase58(),
          '--verbose',
        ],
      ]).toHaveMatchingSpawnOutput({
        code: 0,
        stdout: /successfully refunded to stake account/,
      }),
    )

    expect(
      (await provider.connection.getAccountInfo(bondAccount))?.lamports,
    ).toEqual(await bondRentExempt())
    expect(
      (await provider.connection.getAccountInfo(biggerStakeAccount))?.lamports,
    ).toEqual(biggerStakeLamports + excessLamports)
  })

  it('fail to refund when no bond-funded stake account exists', async () => {
    await transferToBond(LAMPORTS_PER_SOL)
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
        'refund-bond-balance',
        bondAccount.toBase58(),
      ],
    ]).toHaveMatchingSpawnOutput({
      code: 200,
      stdout: /No bond-funded stake account found/,
    })
  })

  it('fail to refund when no excess lamports', async () => {
    await createBondsFundedStakeAccount({
      program,
      provider,
      configAccount,
      lamports: 2 * LAMPORTS_PER_SOL,
      voteAccount,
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
        'refund-bond-balance',
        bondAccount.toBase58(),
      ],
    ]).toHaveMatchingSpawnOutput({
      code: 200,
      stdout: /no lamports above the rent-exempt minimum/,
    })
  })

  function refundCommand(): [string, (string | number)[]] {
    return [
      'pnpm',
      [
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'refund-bond-balance',
        bondAccount.toBase58(),
        '--verbose',
      ],
    ]
  }

  async function bondOwnedStake(vote = voteAccount): Promise<PublicKey> {
    const stakeAccount = await createDelegatedStakeAccount({
      provider,
      lamports: 2 * LAMPORTS_PER_SOL,
      voteAccount: vote,
      withdrawer: bondAccount,
      staker: bondAccount,
    })
    await expectAuthorities(stakeAccount, bondAccount)
    return stakeAccount
  }

  async function expectAuthorities(stakeAccount: PublicKey, owner: PublicKey) {
    const stake = await getStakeAccount(provider, stakeAccount)
    expect(stake.staker).toEqual(owner)
    expect(stake.withdrawer).toEqual(owner)
  }

  it('fund bond-owned stake accounts without excess lamports', async () => {
    const stakeAccounts = [await bondOwnedStake(), await bondOwnedStake()]
    const bondLamports = (await provider.connection.getAccountInfo(bondAccount))
      ?.lamports

    await retryOnEpochRewardsPeriod(() =>
      expect(refundCommand()).toHaveMatchingSpawnOutput({
        code: 0,
        stdout:
          /2 stake account\(s\) owned by bond account .* successfully funded to the bond/,
      }),
    )

    const [bondWithdrawer] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    for (const stakeAccount of stakeAccounts) {
      await expectAuthorities(stakeAccount, bondWithdrawer)
    }
    expect(
      (await provider.connection.getAccountInfo(bondAccount))?.lamports,
    ).toEqual(bondLamports)
  })

  it('fund bond-owned stake account and refund onto it', async () => {
    const stakeAccount = await bondOwnedStake()
    const stakeLamports = (await provider.connection.getAccountInfo(
      stakeAccount,
    ))!.lamports
    const excessLamports = LAMPORTS_PER_SOL
    await transferToBond(excessLamports)

    await retryOnEpochRewardsPeriod(() =>
      expect(refundCommand()).toHaveMatchingSpawnOutput({
        code: 0,
        stdout: /successfully refunded to stake account/,
      }),
    )

    const [bondWithdrawer] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    await expectAuthorities(stakeAccount, bondWithdrawer)
    expect(
      (await provider.connection.getAccountInfo(stakeAccount))?.lamports,
    ).toEqual(stakeLamports + excessLamports)
    expect(
      (await provider.connection.getAccountInfo(bondAccount))?.lamports,
    ).toEqual(await bondRentExempt())
  })

  it('skip bond-owned stake account of another vote account', async () => {
    const { voteAccount: otherVoteAccount } = await createVoteAccount({
      provider,
    })
    const stakeAccount = await bondOwnedStake(otherVoteAccount)

    await expect(refundCommand()).toHaveMatchingSpawnOutput({
      code: 200,
      stdout:
        /no lamports above the rent-exempt minimum .* and no fundable stake account owned by the bond account/,
    })
    await expectAuthorities(stakeAccount, bondAccount)
  })

  it('skip locked bond-owned stake account', async () => {
    const custodian = Keypair.generate()
    const { epoch } = await provider.connection.getEpochInfo()
    const { stakeAccount, withdrawer } = await delegatedStakeAccount({
      provider,
      lamports: 2 * LAMPORTS_PER_SOL,
      voteAccountToDelegate: voteAccount,
      lockup: {
        custodian: custodian.publicKey,
        epoch: epoch + 1000,
        unixTimestamp: 0,
      },
    })
    await authorizeStakeAccount({
      provider,
      stakeAccount,
      authority: withdrawer,
      staker: bondAccount,
      withdrawer: bondAccount,
      custodian,
    })
    await expectAuthorities(stakeAccount, bondAccount)

    await expect(refundCommand()).toHaveMatchingSpawnOutput({
      code: 200,
      stdout: new RegExp(
        `Skipping stake account ${stakeAccount.toBase58()} owned by the bond account: locked`,
      ),
    })
    await expectAuthorities(stakeAccount, bondAccount)
  })

  it('refund onto bond-funded stake account in preference to bond-owned one', async () => {
    const ownedStake = await bondOwnedStake()
    const ownedLamports = (await provider.connection.getAccountInfo(
      ownedStake,
    ))!.lamports
    const fundedLamports = 4 * LAMPORTS_PER_SOL
    const fundedStake = await createBondsFundedStakeAccount({
      program,
      provider,
      configAccount,
      lamports: fundedLamports,
      voteAccount,
    })
    const excessLamports = LAMPORTS_PER_SOL
    await transferToBond(excessLamports)

    await retryOnEpochRewardsPeriod(() =>
      expect(refundCommand()).toHaveMatchingSpawnOutput({
        code: 0,
        stdout: new RegExp(
          `successfully refunded to stake account ${fundedStake.toBase58()}`,
        ),
      }),
    )

    const [bondWithdrawer] = bondsWithdrawerAuthority(
      configAccount,
      program.programId,
    )
    await expectAuthorities(ownedStake, bondWithdrawer)
    expect(
      (await provider.connection.getAccountInfo(ownedStake))?.lamports,
    ).toEqual(ownedLamports)
    expect(
      (await provider.connection.getAccountInfo(fundedStake))?.lamports,
    ).toEqual(fundedLamports + excessLamports)
  })
})
