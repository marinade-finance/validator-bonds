import assert from 'assert'

import { formatYaml } from '@marinade.finance/cli-common'
import { extendJestWithShellMatchers } from '@marinade.finance/jest-shell-matcher'
import { jsonStringify } from '@marinade.finance/ts-common'
import {
  formatToSol,
  loadTestingVoteAccount,
} from '@marinade.finance/validator-bonds-cli-core'
import {
  initConfigInstruction,
  getWithdrawRequest,
  cancelWithdrawRequestInstruction,
  bondsWithdrawerAuthority,
  claimWithdrawRequestInstruction,
  bondMintAddress,
  getConfig,
  getRentExemptStake,
} from '@marinade.finance/validator-bonds-sdk'
import { retryOnEpochRewardsPeriod } from '@marinade.finance/validator-bonds-sdk/__tests__/utils/staking'
import {
  executeInitCommissionProductInstruction,
  executeInitCustomProductInstruction,
} from '@marinade.finance/validator-bonds-sdk/__tests__/utils/testTransactions'
import {
  initTest,
  getAnchorWalletPath,
} from '@marinade.finance/validator-bonds-sdk/__tests__/utils/testValidator'
import {
  createBondsFundedStakeAccount,
  createVoteAccount,
} from '@marinade.finance/validator-bonds-sdk/dist/__tests__/utils/staking'
import {
  executeConfigureConfigInstruction,
  executeInitBondInstruction,
  executeInitConfigInstruction,
  executeInitWithdrawRequestInstruction,
} from '@marinade.finance/validator-bonds-sdk/dist/__tests__/utils/testTransactions'
import {
  U64_MAX,
  executeTxSimple,
  signerWithPubkey,
  transaction,
  waitForNextEpoch,
} from '@marinade.finance/web3js-1x'
import { Keypair, LAMPORTS_PER_SOL } from '@solana/web3.js'
import { PublicKey } from '@solana/web3.js'
import BN from 'bn.js'

import type { AnchorExtendedProvider } from '@marinade.finance/anchor-common'
import type {
  ProductType,
  ProductTypeConfig,
  ValidatorBondsProgram,
} from '@marinade.finance/validator-bonds-sdk'

const UNKNOWN_NOTIFICATIONS_API = {
  env: { ...process.env, NOTIFICATIONS_API_URL: 'unknown' },
}

// 32-slot test epochs can roll over between the transaction and the epoch read
function expectEpochInRange(
  epoch: number,
  epochBefore: number,
  epochAfter: number,
): number {
  expect(epoch).toBeGreaterThanOrEqual(epochBefore)
  expect(epoch).toBeLessThanOrEqual(epochAfter)
  return epoch
}

beforeAll(() => {
  extendJestWithShellMatchers()
})

describe('Show command using CLI', () => {
  let provider: AnchorExtendedProvider
  let program: ValidatorBondsProgram

  beforeAll(() => {
    extendJestWithShellMatchers()
    ;({ provider, program } = initTest('processed'))
  })

  it('show config', async () => {
    const tx = await transaction(provider)
    const admin = Keypair.generate().publicKey
    const operator = Keypair.generate().publicKey
    const { instruction: initConfigIx, configAccount } =
      await initConfigInstruction({
        program,
        admin,
        operator,
        epochsToClaimSettlement: 101,
        slotsToStartSettlementClaiming: 102,
        withdrawLockupEpochs: 103,
      })
    tx.add(initConfigIx)
    const [configKeypair, configPubkey] = signerWithPubkey(configAccount)
    await executeTxSimple(provider.connection, tx, [
      provider.wallet,
      configKeypair,
    ])

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-config',
        configPubkey.toBase58(),
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',
      stdout: formatYaml({
        programId: program.programId,
        publicKey: configPubkey.toBase58(),
        account: {
          adminAuthority: admin.toBase58(),
          operatorAuthority: operator.toBase58(),
          epochsToClaimSettlement: 101,
          withdrawLockupEpochs: 103,
          minimumStakeLamports: LAMPORTS_PER_SOL,
          pauseAuthority: admin.toBase58(),
          paused: false,
          slotsToStartSettlementClaiming: 102,
          minBondMaxStakeWanted: 0,
          reserved: [463],
        },
        bondsWithdrawerAuthority: bondsWithdrawerAuthority(
          configPubkey,
          program.programId,
        )[0].toBase58(),
      }),
    })

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        // for show commands there is ok to provide a non-existing keypair
        '--keypair',
        '/a/b/c/d/e/f/g',
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-config',
        '--admin',
        admin.toBase58(),
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml([
        {
          programId: program.programId,
          publicKey: configPubkey.toBase58(),
          account: {
            adminAuthority: admin.toBase58(),
            operatorAuthority: operator.toBase58(),
            epochsToClaimSettlement: 101,
            withdrawLockupEpochs: 103,
            minimumStakeLamports: LAMPORTS_PER_SOL,
            pauseAuthority: admin.toBase58(),
            paused: false,
            slotsToStartSettlementClaiming: 102,
            minBondMaxStakeWanted: 0,
            reserved: [463],
          },
          bondsWithdrawerAuthority: bondsWithdrawerAuthority(
            configPubkey,
            program.programId,
          )[0].toBase58(),
        },
      ]),
    })

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-config',
        '--admin',
        Keypair.generate().publicKey,
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      // nothing to be found, not-defined admin taken
      stdout: formatYaml([]),
    })

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-config',
        '--operator',
        operator.toBase58(),
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml([
        {
          programId: program.programId,
          publicKey: configPubkey.toBase58(),
          account: {
            adminAuthority: admin.toBase58(),
            operatorAuthority: operator.toBase58(),
            epochsToClaimSettlement: 101,
            withdrawLockupEpochs: 103,
            minimumStakeLamports: LAMPORTS_PER_SOL,
            pauseAuthority: admin.toBase58(),
            paused: false,
            slotsToStartSettlementClaiming: 102,
            minBondMaxStakeWanted: 0,
            reserved: [463],
          },
          bondsWithdrawerAuthority: bondsWithdrawerAuthority(
            configPubkey,
            program.programId,
          )[0].toBase58(),
        },
      ]),
    })
  })

  it('show bond', async () => {
    const { configAccount, adminAuthority } =
      await executeInitConfigInstruction({
        program,
        provider,
        epochsToClaimSettlement: 1,
        withdrawLockupEpochs: 2,
      })
    await executeConfigureConfigInstruction({
      program,
      provider,
      configAccount,
      adminAuthority,
      newMinBondMaxStakeWanted: 1000,
    })
    assert((await provider.connection.getAccountInfo(configAccount)) != null)
    const { voteAccount, validatorIdentity } = await createVoteAccount({
      provider,
    })
    const bondAuthority = Keypair.generate()
    const { bondAccount } = await executeInitBondInstruction({
      program,
      provider,
      configAccount,
      bondAuthority,
      voteAccount,
      validatorIdentity,
      cpmpe: 222,
      maxStakeWanted: 2000 * LAMPORTS_PER_SOL,
    })
    const {
      productType: productTypeCommission,
      configData: configDataCommission,
    } = await executeInitCommissionProductInstruction({
      program,
      provider,
      bondAccount,
      authority: bondAuthority,
      blockBps: 10,
      inflationBps: 20,
      mevBps: null,
    })
    const { productType: productTypeCustom, configData: configDataCustom } =
      await executeInitCustomProductInstruction({
        program,
        provider,
        bondAccount,
        authority: bondAuthority,
        customName: 'gg',
        customProductData: Buffer.from([42]),
      })

    const voteAccountShow = await loadTestingVoteAccount(
      provider.connection,
      voteAccount,
    )
    const bondMint = bondMintAddress(
      bondAccount,
      voteAccountShow.nodePubkey || PublicKey.default,
      program.programId,
    )[0].toBase58()
    const expectedDataNoFunding = {
      programId: program.programId,
      publicKey: bondAccount.toBase58(),
      account: {
        config: configAccount.toBase58(),
        voteAccount: voteAccount.toBase58(),
        authority: bondAuthority.publicKey.toBase58(),
        costPerMillePerEpoch: '222 lamports',
        maxStakeWanted: '2000 SOLs',
      },
    }
    const configsMulti = formatProductType([
      [productTypeCustom, configDataCustom],
      [productTypeCommission, configDataCommission],
    ])
    const expectedDataNoFundingMultiple = {
      ...expectedDataNoFunding,
      configs: configsMulti,
    }
    const expectedDataFundingSingleItem = {
      ...expectedDataNoFunding,
      configs: formatProductType([productTypeCommission, configDataCommission]),
      voteAccount: voteAccountShow,
      amountOwned: '0 SOL',
      amountActive: '0 SOL',
      amountFundable: '0 SOL',
      numberActiveStakeAccounts: 0,
      amountAtSettlements: '0 SOL',
      numberSettlementStakeAccounts: 0,
      amountToWithdraw: '0 SOL',
      withdrawRequest: '<NOT EXISTING>',
      bondMint,
    }
    const expectedDataFundingMultipleItems = {
      ...expectedDataNoFunding,
      configs: configsMulti,
      amountOwned: '0 SOL',
      amountActive: '0 SOL',
      amountFundable: '0 SOL',
      numberActiveStakeAccounts: 0,
      amountAtSettlements: '0 SOL',
      numberSettlementStakeAccounts: 0,
      amountToWithdraw: '0 SOL',
      withdrawRequest: '<NOT EXISTING>',
    }

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        bondAccount.toBase58(),
        '--with-funding',
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml(expectedDataFundingSingleItem),
    })
    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        '--config',
        configAccount.toBase58(),
        voteAccount.toBase58(),
        '--with-funding',
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml(expectedDataFundingSingleItem),
    })
    const identityRegex = new RegExp(
      formatYaml(expectedDataFundingSingleItem),
      'g',
    )
    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        '--config',
        configAccount.toBase58(),
        validatorIdentity.publicKey.toBase58(),
        '--with-funding',
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: identityRegex,
    })

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        '--config',
        configAccount.toBase58(),
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml([expectedDataNoFundingMultiple]),
    })

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        '--config',
        configAccount.toBase58(),
        '-f',
        'yaml',
        '--with-funding',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml([expectedDataFundingMultipleItems]),
    })

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        '--bond-authority',
        bondAuthority.publicKey.toBase58(),
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml([expectedDataNoFundingMultiple]),
    })

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        '--config',
        configAccount.toBase58(),
        '--bond-authority',
        bondAuthority.publicKey.toBase58(),
        '--with-funding',
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml([expectedDataFundingMultipleItems]),
    })

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        Keypair.generate().publicKey,
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 200,
      signal: '',

      stdout:
        /Provided address is neither a bond, vote account, withdraw request, stake account nor validator identity/,
    })
  })

  it('show funded bond', async () => {
    const withdrawLockupEpochs = 0
    const { configAccount } = await executeInitConfigInstruction({
      program,
      provider,
      epochsToClaimSettlement: 1,
      withdrawLockupEpochs,
    })
    assert((await provider.connection.getAccountInfo(configAccount)) != null)
    const { voteAccount, validatorIdentity } = await createVoteAccount({
      provider,
    })
    const bondAuthority = Keypair.generate()
    const { bondAccount } = await executeInitBondInstruction({
      program,
      provider,
      configAccount,
      bondAuthority,
      voteAccount,
      validatorIdentity,
      cpmpe: 1,
    })
    const stakeAccountLamports: number[] = [3, 10, 23].map(
      l => l * LAMPORTS_PER_SOL,
    )
    let lastStakeAccount: PublicKey
    const sumLamports = stakeAccountLamports.reduce((a, b) => a + b, 0)
    for (const lamports of stakeAccountLamports) {
      lastStakeAccount = await createBondsFundedStakeAccount({
        program,
        provider,
        configAccount,
        voteAccount,
        lamports,
      })
    }
    const bondMint = bondMintAddress(
      bondAccount,
      validatorIdentity.publicKey,
      program.programId,
    )[0].toBase58()
    const { minimumStakeLamports } = await getConfig(program, configAccount)
    const stakeAccountFloor =
      (await getRentExemptStake(provider)) + minimumStakeLamports.toNumber()
    const fundableLamports =
      sumLamports - stakeAccountFloor * stakeAccountLamports.length

    const expectedDataNoFunding = {
      programId: program.programId,
      publicKey: bondAccount,
      account: {
        config: configAccount,
        voteAccount: voteAccount,
        authority: bondAuthority.publicKey,
        costPerMillePerEpoch: '1 lamport',
        maxStakeWanted: '0 SOL',
      },
      configs: [],
    }
    const voteAccountShow = await loadTestingVoteAccount(
      provider.connection,
      voteAccount,
    )
    const expectedData = {
      ...expectedDataNoFunding,
      voteAccount: voteAccountShow,
      amountOwned: '0 SOL',
      amountActive: '0 SOL',
      amountFundable: '0 SOL',
      numberActiveStakeAccounts: stakeAccountLamports.length,
      amountAtSettlements: '0 SOL',
      numberSettlementStakeAccounts: 0,
      amountToWithdraw: '0 SOL',
      withdrawRequest: '<NOT EXISTING>',
      bondMint,
    }

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        bondAccount.toBase58(),
        '--with-funding',
        '--commitment',
        'processed',
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml({
        ...expectedData,
        amountOwned: `${sumLamports / LAMPORTS_PER_SOL} SOLs`,
        amountActive: `${sumLamports / LAMPORTS_PER_SOL} SOLs`,
        amountFundable: formatToSol(fundableLamports),
      }),
    })

    const epochBeforeInit = (await provider.connection.getEpochInfo()).epoch
    const { withdrawRequestAccount } =
      await executeInitWithdrawRequestInstruction({
        program,
        provider,
        configAccount,
        bondAccount,
        validatorIdentity,
        amount: LAMPORTS_PER_SOL * 2,
      })
    const withdrawRequestData = await getWithdrawRequest(
      program,
      withdrawRequestAccount,
    )
    const withdrawRequestEpoch = expectEpochInRange(
      withdrawRequestData.epoch.toNumber(),
      epochBeforeInit,
      (await provider.connection.getEpochInfo()).epoch,
    )
    const withdrawRequestAmount = withdrawRequestData.requestedAmount.toNumber()

    const expectedDataWithdrawRequestBefore = {
      ...expectedDataNoFunding,
      voteAccount: voteAccountShow,
      amountOwned: `${sumLamports / LAMPORTS_PER_SOL} SOLs`,
      amountActive: `${
        (sumLamports - withdrawRequestAmount) / LAMPORTS_PER_SOL
      } SOLs`,
      amountFundable: formatToSol(fundableLamports),
      numberActiveStakeAccounts: stakeAccountLamports.length,
      amountAtSettlements: '0 SOL',
      numberSettlementStakeAccounts: 0,
      amountToWithdraw: `${withdrawRequestAmount / LAMPORTS_PER_SOL} SOLs`,
    }
    const expectedDataWithdrawRequestAfter = {
      withdrawRequest: {
        publicKey: withdrawRequestAccount.toBase58(),
        account: {
          voteAccount: withdrawRequestData.voteAccount.toBase58(),
          bond: bondAccount.toBase58(),
          epoch: withdrawRequestEpoch,
          requestedAmount: `${withdrawRequestAmount / LAMPORTS_PER_SOL} SOLs`,
          withdrawnAmount: '0 SOL',
        },
      },
      bondMint,
    }
    // waiting for next epoch to make sure the withdraw request claiming is over
    await waitForNextEpoch(provider.connection, 15)

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        bondAccount.toBase58(),
        '--with-funding',
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml({
        ...expectedDataWithdrawRequestBefore,
        ...expectedDataWithdrawRequestAfter,
      }),
    })

    // check show-bond to work with vote account, withdraw request addresses and stake account
    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        voteAccount.toBase58(),
        '--config',
        configAccount.toBase58(),
        '--with-funding',
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml({
        ...expectedDataWithdrawRequestBefore,
        ...expectedDataWithdrawRequestAfter,
      }),
    })

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        withdrawRequestAccount.toBase58(),
        '--with-funding',
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml({
        ...expectedDataWithdrawRequestBefore,
        ...expectedDataWithdrawRequestAfter,
      }),
    })

    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        lastStakeAccount!.toBase58(),
        '--config',
        configAccount.toBase58(),
        '--with-funding',
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: new RegExp(
        `${lastStakeAccount!.toBase58()} is a STAKE ACCOUNT.*vote account ${voteAccount.toBase58()}`,
      ),
    })

    const { instruction: ixCancel } = await cancelWithdrawRequestInstruction({
      program,
      withdrawRequestAccount,
      authority: validatorIdentity,
      bondAccount,
      voteAccount,
    })
    await provider.sendIx([validatorIdentity], ixCancel)
    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        bondAccount.toBase58(),
        '--with-funding',
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml({
        ...expectedData,
        amountOwned: `${sumLamports / LAMPORTS_PER_SOL} SOLs`,
        amountActive: `${sumLamports / LAMPORTS_PER_SOL} SOLs`,
        amountFundable: formatToSol(fundableLamports),
      }),
    })

    // withdraw what's possible, i.e., ALL
    const bnLamportsPerSol = new BN(LAMPORTS_PER_SOL)
    const { div: activeDiv, mod: activeMod } = new BN(sumLamports)
      .sub(U64_MAX)
      .divmod(bnLamportsPerSol)
    const withdrawingAmount =
      stakeAccountLamports[stakeAccountLamports.length - 1] || 0
    const { div: withdrawingDiv } = new BN(withdrawingAmount).divmod(
      bnLamportsPerSol,
    )
    // sum of all numbers in stakeAccountLamports.
    const leftStakeAccountAmount = new BN(
      stakeAccountLamports.reduce((a, b) => a + b, 0) - withdrawingAmount,
    )
      .div(bnLamportsPerSol)
      .toNumber()
    const epochBeforeInit2 = (await provider.connection.getEpochInfo()).epoch
    const { withdrawRequestAccount: toWithdrawRequestAcc } =
      await executeInitWithdrawRequestInstruction({
        program,
        provider,
        configAccount,
        bondAccount,
        validatorIdentity,
        amount: U64_MAX,
      })
    const epoch2 = expectEpochInRange(
      (
        await getWithdrawRequest(program, toWithdrawRequestAcc)
      ).epoch.toNumber(),
      epochBeforeInit2,
      (await provider.connection.getEpochInfo()).epoch,
    )
    await waitForNextEpoch(provider.connection, 15)
    const { instruction, splitStakeAccount } =
      await claimWithdrawRequestInstruction({
        program,
        authority: bondAuthority,
        withdrawRequestAccount: toWithdrawRequestAcc,
        bondAccount,
        stakeAccount: lastStakeAccount!,
      })
    await retryOnEpochRewardsPeriod(() =>
      provider.sendIx([bondAuthority, splitStakeAccount], instruction),
    )
    await expect([
      'pnpm',
      [
        '--silent',
        'cli',
        '--keypair',
        getAnchorWalletPath(),
        '-u',
        provider.connection.rpcEndpoint,
        '--program-id',
        program.programId.toBase58(),
        'show-bond',
        bondAccount.toBase58(),
        '--with-funding',
        '-f',
        'yaml',
      ],
      UNKNOWN_NOTIFICATIONS_API,
    ]).toHaveMatchingSpawnOutput({
      code: 0,
      signal: '',

      stdout: formatYaml({
        ...expectedData,
        amountOwned: `${leftStakeAccountAmount} SOLs`,
        amountActive: `${activeDiv.toString()}.${activeMod
          .muln(-1)
          .toString()
          .padStart(9, '0')} SOLs`,
        amountFundable: formatToSol(
          fundableLamports - (withdrawingAmount - stakeAccountFloor),
        ),
        amountToWithdraw: `${leftStakeAccountAmount.toString()} SOLs`,
        numberActiveStakeAccounts: stakeAccountLamports.length - 1,
        withdrawRequest: {
          publicKey: withdrawRequestAccount.toBase58(),
          account: {
            voteAccount: withdrawRequestData.voteAccount.toBase58(),
            bond: bondAccount.toBase58(),
            epoch: epoch2,
            requestedAmount: '<ALL>',
            withdrawnAmount: `${withdrawingDiv.toString()} SOLs`,
          },
        },
      }),
    })
  })
})

type FormatProduct = [ProductType, ProductTypeConfig]

/* eslint-disable @typescript-eslint/no-explicit-any, @typescript-eslint/no-unsafe-return */
function formatProductType(input: FormatProduct | FormatProduct[]): object {
  const result: any[] = []

  const items: FormatProduct[] = Array.isArray(input[0])
    ? (input as FormatProduct[])
    : [input as FormatProduct]

  for (const [productType, configData] of items) {
    if (configData.commission) {
      const commission = configData.commission[0]
      result.push({
        productType: 'commission',
        configData: {
          commission: {
            inflationBps: commission.inflationBps?.toNumber() ?? null,
            mevBps: commission.mevBps?.toNumber() ?? null,
            blockBps: commission.blockBps?.toNumber() ?? null,
          },
        },
      })
      // eslint-disable-next-line @typescript-eslint/no-unnecessary-condition -- safety net for a future ProductTypeConfig variant; `satisfies never` below turns that into a build error first
    } else if (configData.custom) {
      const customBuffer = Buffer.from(configData.custom[0])
      result.push({
        productType: productType.custom?.[0],
        configData: [...customBuffer.values()],
      })
    } else {
      throw new Error(
        `formatProductType: Unknown config data format: ${jsonStringify(
          configData satisfies never,
        )}`,
      )
    }
  }
  return result
}
