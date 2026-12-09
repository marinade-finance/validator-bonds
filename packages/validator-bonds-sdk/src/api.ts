import assert from 'assert'

import { bs58 } from '@coral-xyz/anchor/dist/cjs/utils/bytes'
import {
  jsonStringify,
  logDebug,
  type LoggerPlaceholder,
} from '@marinade.finance/ts-common'
import {
  getAccountInfoAddresses,
  getMultipleAccounts,
} from '@marinade.finance/web3js-1x'
import { PublicKey } from '@solana/web3.js'
import BN from 'bn.js'

import { ProductTypes } from './productBond'
import {
  bondAddress,
  withdrawRequestAddress,
  settlementAddress,
  uintToBuffer,
  bondsWithdrawerAuthority,
  settlementClaimsAddress,
  bondProductAddress,
  BOND_ACCOUNT_DISCRIMINATOR,
  SETTLEMENT_ACCOUNT_DISCRIMINATOR,
  BOND_PRODUCT_ACCOUNT_DISCRIMINATOR,
  SETTLEMENT_CLAIMS_ACCOUNT_DISCRIMINATOR,
  WITHDRAW_REQUEST_ACCOUNT_DISCRIMINATOR,
} from './sdk'
import { decodeSettlementClaimsData } from './settlementClaims'
import { findStakeAccounts } from './web3.js'

import type {
  ValidatorBondsProgram,
  Config,
  Bond,
  WithdrawRequest,
  Settlement,
  BondProduct,
  ProductType,
} from './sdk'
import type { SettlementClaimsBitmap } from './settlementClaims'
import type { StakeAccountParsed } from './web3.js'
import type { ProgramAccount } from '@coral-xyz/anchor'
import type {
  ProgramAccountInfo,
  ProgramAccountInfoNoData,
  ProgramAccountInfoNullable,
  ProgramAccountWithInfoNullable,
} from '@marinade.finance/web3js-1x'
import type {
  AccountInfo,
  EpochInfo,
  GetProgramAccountsFilter,
} from '@solana/web3.js'

export const MAX_BPS = new BN(10_000)
export const ZERO_BN = new BN(0)

export async function getConfig(
  program: ValidatorBondsProgram,
  address: PublicKey,
): Promise<Config> {
  return program.account.config.fetch(address)
}

export async function findConfigs({
  program,
  adminAuthority,
  operatorAuthority,
}: {
  program: ValidatorBondsProgram
  adminAuthority?: PublicKey
  operatorAuthority?: PublicKey
}): Promise<ProgramAccount<Config>[]> {
  const filters = []
  if (adminAuthority) {
    filters.push({
      memcmp: {
        bytes: adminAuthority.toBase58(),
        // 8 anchor offset
        offset: 8,
      },
    })
  }
  if (operatorAuthority) {
    filters.push({
      memcmp: {
        bytes: operatorAuthority.toBase58(),
        // 8 anchor offset + first data 32B admin pubkey
        offset: 40,
      },
    })
  }
  return await program.account.config.all(filters)
}

export async function getBond(
  program: ValidatorBondsProgram,
  address: PublicKey,
): Promise<Bond> {
  return program.account.bond.fetch(address)
}

export async function getMultipleBonds({
  program,
  addresses,
}: {
  program: ValidatorBondsProgram
  addresses: PublicKey[]
}): Promise<ProgramAccountWithInfoNullable<Bond>[]> {
  const accounts = await getMultiAccounts({ program, addresses })
  return accounts.map(({ publicKey, account: accountInfo }) =>
    mapAccountInfoToProgramAccount<Bond>(
      program,
      accountInfo,
      publicKey,
      'bond',
    ),
  )
}

export async function findBonds({
  program,
  configAccount,
  voteAccount,
  bondAuthority,
}: {
  program: ValidatorBondsProgram
  configAccount?: PublicKey
  voteAccount?: PublicKey
  bondAuthority?: PublicKey
}): Promise<ProgramAccount<Bond>[]> {
  if (configAccount && voteAccount) {
    const [bondAccount] = bondAddress(
      configAccount,
      voteAccount,
      program.programId,
    )
    const bondData = await program.account.bond.fetch(bondAccount)
    return [{ publicKey: bondAccount, account: bondData }]
  }
  const filters: GetProgramAccountsFilter[] = []
  if (configAccount) {
    filters.push({
      memcmp: {
        bytes: configAccount.toBase58(),
        // 8 anchor offset
        offset: 8,
      },
    })
  }
  if (voteAccount) {
    filters.push({
      memcmp: {
        bytes: voteAccount.toBase58(),
        // 8 anchor offset + first data 32B config pubkey
        offset: 40,
      },
    })
  }
  if (bondAuthority) {
    filters.push({
      memcmp: {
        bytes: bondAuthority.toBase58(),
        // 8 anchor offset + 32B config pubkey + 32B validator vote pubkey
        offset: 72,
      },
    })
  }

  filters.push({ memcmp: { bytes: BOND_ACCOUNT_DISCRIMINATOR, offset: 0 } })
  const addresses = await getAccountInfoAddresses({
    connection: program.provider.connection,
    programId: program.programId,
    filters,
  })
  return (await getMultipleBonds({ program, addresses }))
    .filter(d => d.account !== null)
    .map(d => d as ProgramAccount<Bond>)
}

export async function getWithdrawRequest(
  program: ValidatorBondsProgram,
  address: PublicKey,
): Promise<WithdrawRequest> {
  return program.account.withdrawRequest.fetch(address)
}

export async function getMultipleWithdrawRequests({
  program,
  addresses,
}: {
  program: ValidatorBondsProgram
  addresses: PublicKey[]
}): Promise<ProgramAccountWithInfoNullable<WithdrawRequest>[]> {
  const accounts = await getMultiAccounts({ program, addresses })
  return accounts.map(({ publicKey, account: accountInfo }) =>
    mapAccountInfoToProgramAccount<WithdrawRequest>(
      program,
      accountInfo,
      publicKey,
      'withdrawRequest',
    ),
  )
}

export async function findWithdrawRequests({
  program,
  voteAccount,
  bond,
  epoch,
}: {
  program: ValidatorBondsProgram
  voteAccount?: PublicKey
  bond?: PublicKey
  epoch?: EpochInfo | number | BN | bigint
}): Promise<ProgramAccount<WithdrawRequest>[]> {
  if (bond) {
    const [withdrawRequestAccount] = withdrawRequestAddress(
      bond,
      program.programId,
    )
    const withdrawRequestData =
      await program.account.withdrawRequest.fetchNullable(
        withdrawRequestAccount,
      )
    return withdrawRequestData
      ? [{ publicKey: withdrawRequestAccount, account: withdrawRequestData }]
      : []
  }
  const filters = []
  if (voteAccount) {
    filters.push({
      memcmp: {
        bytes: voteAccount.toBase58(),
        // 8 anchor offset
        offset: 8,
      },
    })
  }
  if (epoch) {
    filters.push({
      memcmp: {
        bytes: bs58.encode(uintToBuffer(epoch)),
        // 8 anchor offset + 32B validator vote pubkey + 32B bond pubkey
        offset: 72,
      },
    })
  }
  filters.push({
    memcmp: { bytes: WITHDRAW_REQUEST_ACCOUNT_DISCRIMINATOR, offset: 0 },
  })
  const addresses = await getAccountInfoAddresses({
    connection: program.provider.connection,
    programId: program.programId,
    filters,
  })
  return (await getMultipleWithdrawRequests({ program, addresses }))
    .filter(d => d.account !== null)
    .map(d => d as ProgramAccount<WithdrawRequest>)
}

export async function getSettlement(
  program: ValidatorBondsProgram,
  address: PublicKey,
): Promise<Settlement> {
  return program.account.settlement.fetch(address)
}

export async function getMultipleSettlements({
  program,
  addresses,
}: {
  program: ValidatorBondsProgram
  addresses: PublicKey[]
}): Promise<ProgramAccountWithInfoNullable<Settlement>[]> {
  const accounts = await getMultiAccounts({ program, addresses })
  return accounts.map(({ publicKey, account: accountInfo }) =>
    mapAccountInfoToProgramAccount<Settlement>(
      program,
      accountInfo,
      publicKey,
      'settlement',
    ),
  )
}

export async function findSettlements({
  program,
  bond,
  merkleRoot,
  epoch,
}: {
  program: ValidatorBondsProgram
  bond?: PublicKey
  merkleRoot?: Uint8Array | Buffer | number[]
  epoch?: number | BN | EpochInfo
}): Promise<ProgramAccount<Settlement>[]> {
  if (bond && merkleRoot && epoch) {
    const [settlementAccount] = settlementAddress(
      bond,
      merkleRoot,
      epoch,
      program.programId,
    )
    const settlementData =
      await program.account.settlement.fetchNullable(settlementAccount)
    return settlementData
      ? [{ publicKey: settlementAccount, account: settlementData }]
      : []
  }
  const filters = []
  if (bond) {
    filters.push({
      memcmp: {
        bytes: bond.toBase58(),
        // 8 anchor offset
        offset: 8,
      },
    })
  }
  if (merkleRoot) {
    filters.push({
      memcmp: {
        bytes: bs58.encode(merkleRoot),
        // 8 anchor offset + 32B bond pubkey + 32B settlement authority
        offset: 72,
      },
    })
  }
  filters.push({
    memcmp: { bytes: SETTLEMENT_ACCOUNT_DISCRIMINATOR, offset: 0 },
  })
  const addresses = await getAccountInfoAddresses({
    connection: program.provider.connection,
    programId: program.programId,
    filters,
  })
  return (await getMultipleSettlements({ program, addresses }))
    .filter(d => d.account !== null)
    .map(d => d as ProgramAccount<Settlement>)
}

export async function getSettlementClaims(
  program: ValidatorBondsProgram,
  address: PublicKey,
): Promise<SettlementClaimsBitmap> {
  const account = await program.provider.connection.getAccountInfo(address)
  if (account === null) {
    throw new Error(
      `getSettlementClaims: account ${address.toBase58()} not found at ${program.provider.connection.rpcEndpoint}`,
    )
  }
  return decodeSettlementClaimsData(program, account)
}

export async function getSettlementClaimsBySettlement(
  program: ValidatorBondsProgram,
  settlement: PublicKey,
): Promise<SettlementClaimsBitmap> {
  const [address] = settlementClaimsAddress(settlement, program.programId)
  return await getSettlementClaims(program, address)
}

export async function isClaimed(
  program: ValidatorBondsProgram,
  settlement: PublicKey,
  index: number | BN,
): Promise<boolean> {
  const settlementClaims = await getSettlementClaimsBySettlement(
    program,
    settlement,
  )
  return settlementClaims.bitmap.isSet(index)
}

export async function getMultipleSettlementClaims({
  program,
  addresses,
}: {
  program: ValidatorBondsProgram
  addresses: PublicKey[]
}): Promise<ProgramAccountWithInfoNullable<SettlementClaimsBitmap>[]> {
  const accounts = await getMultiAccounts({ program, addresses })
  return accounts.map(({ publicKey, account: accountInfo }) => {
    if (accountInfo === null) {
      return { publicKey, account: null, accountInfo: null }
    } else {
      return {
        publicKey,
        account: decodeSettlementClaimsData(program, accountInfo),
        accountInfo,
      }
    }
  })
}

export async function findSettlementClaims({
  program,
  settlement,
}: {
  program: ValidatorBondsProgram
  settlement?: PublicKey
}): Promise<ProgramAccount<SettlementClaimsBitmap>[]> {
  const filters = []
  if (settlement) {
    filters.push({
      memcmp: {
        bytes: settlement.toBase58(),
        // 8 anchor offset
        offset: 8,
      },
    })
  }

  filters.push({
    memcmp: { bytes: SETTLEMENT_CLAIMS_ACCOUNT_DISCRIMINATOR, offset: 0 },
  })
  const addresses = await getAccountInfoAddresses({
    connection: program.provider.connection,
    programId: program.programId,
    filters,
  })
  return (await getMultipleSettlementClaims({ program, addresses }))
    .filter(d => d.account !== null)
    .map(d => d as ProgramAccount<SettlementClaimsBitmap>)
}

function parseNotLocked(
  stakeAccounts: ProgramAccountInfo<StakeAccountParsed>[],
): ProgramAccountInfo<StakeAccountParsed>[] {
  return stakeAccounts.filter(
    stakeAccount => !stakeAccount.account.data.isLockedUp,
  )
}

export async function getBondProduct(
  program: ValidatorBondsProgram,
  address: PublicKey,
): Promise<BondProduct> {
  return program.account.bondProduct.fetch(address)
}

export async function getMultipleBondProducts({
  program,
  addresses,
}: {
  program: ValidatorBondsProgram
  addresses: PublicKey[]
}): Promise<ProgramAccountWithInfoNullable<BondProduct>[]> {
  const accounts = await getMultiAccounts({ program, addresses })
  return accounts.map(({ publicKey, account: accountInfo }) =>
    mapAccountInfoToProgramAccount<BondProduct>(
      program,
      accountInfo,
      publicKey,
      'bondProduct',
    ),
  )
}

export async function findBondProducts({
  program,
  bond,
  voteAccount,
  configAccount,
  productType,
  logger,
}: {
  program: ValidatorBondsProgram
  bond?: PublicKey
  voteAccount?: PublicKey
  configAccount?: PublicKey
  productType?: ProductType
  logger?: LoggerPlaceholder
}): Promise<ProgramAccount<BondProduct>[]> {
  if (voteAccount && configAccount) {
    const [bondCalculated] = bondAddress(
      configAccount,
      voteAccount,
      program.programId,
    )
    if (bond && !bond.equals(bondCalculated)) {
      throw new Error(
        `Bond address calculated (from config: ${configAccount.toBase58()} and vote: ${voteAccount.toBase58()}) ` +
          `(${bondCalculated.toBase58()}) does not match provided bond address (${bond.toBase58()})`,
      )
    }
    if (!bond) {
      bond = bondCalculated
    }
  }
  if (bond && productType) {
    const [bondProductAccount, bump] = bondProductAddress(
      bond,
      productType,
      program.programId,
    )
    logDebug(
      logger,
      `findBondProducts: derived bond product account ${bondProductAccount.toBase58()}[${bump}] ` +
        `from bond ${bond.toBase58()} and product type ${jsonStringify(productType)}`,
    )
    const bondProductData =
      await program.account.bondProduct.fetchNullable(bondProductAccount)
    return bondProductData
      ? [{ publicKey: bondProductAccount, account: bondProductData }]
      : []
  }
  const filters = []
  if (configAccount) {
    filters.push({
      memcmp: {
        bytes: configAccount.toBase58(),
        offset: 8, // 8 anchor offset
      },
    })
  }
  if (bond) {
    filters.push({
      memcmp: {
        bytes: bond.toBase58(),
        offset: 40,
      },
    })
  }
  if (voteAccount) {
    filters.push({
      memcmp: {
        bytes: voteAccount.toBase58(),
        offset: 72,
      },
    })
  }
  if (productType) {
    filters.push({
      memcmp: {
        bytes: bs58.encode(ProductTypes.discriminant(productType)),
        // 8 anchor offset + 3 * 32B pubkeys
        offset: 104,
      },
    })
  }
  filters.push({
    memcmp: { bytes: BOND_PRODUCT_ACCOUNT_DISCRIMINATOR, offset: 0 },
  })
  const addresses = await getAccountInfoAddresses({
    connection: program.provider.connection,
    programId: program.programId,
    filters,
  })
  return (await getMultipleBondProducts({ program, addresses }))
    .filter(d => d.account !== null)
    .map(d => d as ProgramAccount<BondProduct>)
}

export type RpcConfigApiCalls = { waitApiCallMs: number }

export async function findConfigStakeAccounts({
  program,
  configAccount,
  withdrawer,
  currentEpoch,
}: {
  program: ValidatorBondsProgram
  configAccount?: PublicKey
  withdrawer?: PublicKey
  currentEpoch?: number | BN
}): Promise<ProgramAccountInfo<StakeAccountParsed>[]> {
  if (withdrawer === undefined && configAccount === undefined) {
    throw new Error(
      'findConfigStakeAccounts: configAccount or withdrawer must be provided',
    )
  }
  if (withdrawer === undefined) {
    assert(configAccount !== undefined, 'configAccount is known here')
    ;[withdrawer] = bondsWithdrawerAuthority(configAccount, program.programId)
  }
  currentEpoch =
    currentEpoch ?? (await program.provider.connection.getEpochInfo()).epoch
  const stakeAccounts = await findStakeAccounts({
    connection: program.provider.connection,
    withdrawer,
    currentEpoch,
  })
  // for stake accounts considered to be under the bond, we consider it cannot be locked
  return parseNotLocked(stakeAccounts)
}

async function findBondStakeAccountsHelper({
  program,
  bondAccount,
  configAccount,
  voteAccount,
  withdrawer,
  staker,
  currentEpoch,
}: {
  program: ValidatorBondsProgram
  configAccount: PublicKey
  bondAccount?: PublicKey
  voteAccount?: PublicKey
  withdrawer?: PublicKey
  staker?: PublicKey
  currentEpoch?: number | BN
}): Promise<ProgramAccountInfo<StakeAccountParsed>[]> {
  if (!bondAccount && voteAccount) {
    bondAccount = bondAddress(configAccount, voteAccount, program.programId)[0]
  } else if (!bondAccount) {
    throw new Error(
      'getBondData: bondAccount or (voteAccount and configAccount) must be provided',
    )
  }
  if (withdrawer === undefined) {
    ;[withdrawer] = bondsWithdrawerAuthority(configAccount, program.programId)
  }
  if (voteAccount === undefined) {
    const bondData = await getBond(program, bondAccount)
    voteAccount = bondData.voteAccount
  }
  const stakeAccounts = await findStakeAccounts({
    connection: program.provider.connection,
    withdrawer,
    staker,
    voter: voteAccount,
    currentEpoch,
  })
  // for stake accounts considered to be under the bond, we consider it cannot be locked
  return parseNotLocked(stakeAccounts)
}

export async function findBondStakeAccounts(args: {
  program: ValidatorBondsProgram
  configAccount: PublicKey
  bondAccount?: PublicKey
  voteAccount?: PublicKey
  currentEpoch?: number | BN
}): Promise<ProgramAccountInfo<StakeAccountParsed>[]> {
  return findBondStakeAccountsHelper(args)
}

export async function findBondNonSettlementStakeAccounts(args: {
  program: ValidatorBondsProgram
  configAccount: PublicKey
  bondAccount?: PublicKey
  voteAccount?: PublicKey
  currentEpoch?: number | BN
}): Promise<ProgramAccountInfo<StakeAccountParsed>[]> {
  const [withdrawerAuthority] = bondsWithdrawerAuthority(
    args.configAccount,
    args.program.programId,
  )
  return findBondStakeAccountsHelper({ ...args, staker: withdrawerAuthority })
}

export type BondDataWithFunding = {
  bondAccount: PublicKey
  voteAccount: PublicKey
  amountOwned: BN
  amountActive: BN
  amountFundable: BN
  numberActiveStakeAccounts: number
  amountAtSettlements: BN
  numberSettlementStakeAccounts: number
  amountToWithdraw: BN
  epochsToElapseToWithdraw: BN | undefined
  withdrawRequest: ProgramAccount<WithdrawRequest> | undefined
  amountFundedAtBond: BN
  bondFundedStakeAccounts: ProgramAccountInfo<StakeAccountParsed>[]
  settlementFundedStakeAccounts: ProgramAccountInfo<StakeAccountParsed>[]
}

function calculateFundedAmount(
  stakeAccounts:
    ProgramAccountInfoNoData[] | ProgramAccountInfo<StakeAccountParsed>[],
): { amount: BN } {
  const amount = stakeAccounts
    .map(stakeAccount => stakeAccount.account.lamports)
    .reduce((sum, lamports) => sum.add(new BN(lamports)), ZERO_BN)
  return { amount }
}

/**
 * Sums the lamports each stake account holds above the floor that fund_settlement never moves:
 * its stored rent exempt reserve plus the config minimum stake.
 * @param stakeAccounts bond-funded stake accounts
 * @param minimumStakeLamports `minimumStakeLamports` of the bonds config
 * @returns lamports the program can move into settlements
 */
export function calculateFundableAmount(
  stakeAccounts: ProgramAccountInfo<StakeAccountParsed>[],
  minimumStakeLamports: BN,
): BN {
  return stakeAccounts.reduce((sum, { account }) => {
    const { rentExemptReserve } = account.data
    if (rentExemptReserve === null) {
      return sum
    }
    const fundable = new BN(account.lamports).sub(
      rentExemptReserve.add(minimumStakeLamports),
    )
    return fundable.gtn(0) ? sum.add(fundable) : sum
  }, ZERO_BN)
}

export async function getBondsFunding({
  program,
  configAccount,
  bondAccounts,
  voteAccounts,
  currentEpoch,
}: {
  program: ValidatorBondsProgram
  configAccount: PublicKey
  bondAccounts?: (PublicKey | undefined)[]
  voteAccounts?: (PublicKey | undefined)[]
  currentEpoch?: number | BN
}): Promise<BondDataWithFunding[]> {
  const maxLength = Math.max(
    bondAccounts?.length ?? 0,
    voteAccounts?.length ?? 0,
  )
  bondAccounts = bondAccounts?.length
    ? bondAccounts
    : Array(maxLength).fill(undefined)
  voteAccounts = voteAccounts?.length
    ? voteAccounts
    : Array(maxLength).fill(undefined)
  if (bondAccounts.length !== voteAccounts.length) {
    throw new Error('getBondsFunding: bondAccounts and voteAccounts must match')
  }
  if (
    bondAccounts.some(
      (bondAccount, i) =>
        bondAccount === undefined && voteAccounts[i] === undefined,
    )
  ) {
    throw new Error(
      'getBondsFunding: bondAccounts or voteAccounts must be provided for every record',
    )
  }

  const inputData: Map<
    string,
    {
      voteAccount: PublicKey
      withdrawRequest?: ProgramAccount<WithdrawRequest>
    }
  > = new Map()
  // derive all bond addresses
  for (let i = 0; i < bondAccounts.length; i++) {
    let bondAccountAddress = bondAccounts[i]
    const voteAccountAddress = voteAccounts[i]
    if (bondAccounts[i] === undefined && voteAccountAddress !== undefined) {
      bondAccountAddress = bondAddress(
        configAccount,
        voteAccountAddress,
        program.programId,
      )[0]
    }
    assert(
      bondAccountAddress !== undefined,
      'bond account address is known here',
    )
    inputData.set(bondAccountAddress.toBase58(), {
      voteAccount: voteAccountAddress ?? PublicKey.default,
    })
  }

  // searching for all vote accounts for each bond
  const bondsWithUnknownVoteAccount = Array.from(inputData.entries())
    .filter(([, { voteAccount }]) => voteAccount.equals(PublicKey.default))
    .map(([bondAccount]) => new PublicKey(bondAccount))
  const bondsDataWithUnknownVoteAccount = await getMultipleBonds({
    program,
    addresses: bondsWithUnknownVoteAccount,
  })
  for (const bondData of bondsDataWithUnknownVoteAccount) {
    if (bondData.account === null) {
      throw new Error(
        'getBondsFunding: cannot get bond data for bond address ' +
          bondData.publicKey.toBase58() +
          '; required for vote account derivation',
      )
    }
    const bondInnerSetData = inputData.get(bondData.publicKey.toBase58())
    assert(bondInnerSetData !== undefined, 'bondInnerSetData is known here')
    bondInnerSetData.voteAccount = bondData.account.voteAccount
  }
  // getting info on withdraw requests for each bond (maybe it does not exist)
  const withdrawRequestAddresses = Array.from(inputData.keys()).map(
    bondAccount =>
      withdrawRequestAddress(new PublicKey(bondAccount), program.programId)[0],
  )
  const withdrawRequestsData = await getMultipleWithdrawRequests({
    program,
    addresses: withdrawRequestAddresses,
  })
  for (const withdrawRequestData of withdrawRequestsData) {
    if (
      withdrawRequestData.account === null ||
      withdrawRequestData.accountInfo === null
    ) {
      continue
    }
    const bondInnerSetData = inputData.get(
      withdrawRequestData.account.bond.toBase58(),
    )
    assert(bondInnerSetData !== undefined, 'bondInnerSetData is known here')
    // we know the account is not null, i.e., we can set it as ProgramAccount instead of ProgramAccountNullable
    bondInnerSetData.withdrawRequest = {
      publicKey: withdrawRequestData.publicKey,
      account: withdrawRequestData.account,
    }
  }
  currentEpoch =
    currentEpoch ?? (await program.provider.connection.getEpochInfo()).epoch
  currentEpoch = new BN(currentEpoch)
  // get bond related stake accounts to find the funding
  const allStakeAccounts = await findConfigStakeAccounts({
    program,
    configAccount,
    currentEpoch,
  })

  const bondFundedStakeAccounts = allStakeAccounts
    // filter OUT the stake accounts that are in a settlement
    .filter(
      stakeAccount =>
        stakeAccount.account.data.voter !== null &&
        stakeAccount.account.data.withdrawer !== null &&
        stakeAccount.account.data.staker !== null &&
        stakeAccount.account.data.withdrawer.equals(
          stakeAccount.account.data.staker,
        ),
    )
  const settlementStakers = new Set<string>()
  for (const { account } of await findSettlements({ program })) {
    const bondData = inputData.get(account.bond.toBase58())
    if (bondData !== undefined) {
      settlementStakers.add(
        `${bondData.voteAccount.toBase58()}:${account.stakerAuthority.toBase58()}`,
      )
    }
  }
  const settlementsStakeAccounts = allStakeAccounts
    // filter for the stake accounts that are IN a live settlement of the bond
    .filter(
      stakeAccount =>
        stakeAccount.account.data.voter !== null &&
        stakeAccount.account.data.staker !== null &&
        settlementStakers.has(
          `${stakeAccount.account.data.voter.toBase58()}:${stakeAccount.account.data.staker.toBase58()}`,
        ),
    )
  const bondFundedStakeAccountsMap = groupByVoter(bondFundedStakeAccounts)
  const settlementsStakeAccountsMap = groupByVoter(settlementsStakeAccounts)

  const configData = await getConfig(program, configAccount)
  const withdrawLockupEpochs = configData.withdrawLockupEpochs

  return Array.from(inputData.entries()).map(
    ([bondAccount, { voteAccount, withdrawRequest }]) => {
      const bondFunded =
        bondFundedStakeAccountsMap.get(voteAccount.toBase58()) ??
        ([] as ProgramAccountInfo<StakeAccountParsed>[])
      const settlementFunded =
        settlementsStakeAccountsMap.get(voteAccount.toBase58()) ??
        ([] as ProgramAccountInfo<StakeAccountParsed>[])

      const { amount: amountFundedAtBond } = calculateFundedAmount(bondFunded)
      const { amount: amountAtSettlements } =
        calculateFundedAmount(settlementFunded)
      const amountOwned = amountFundedAtBond.add(amountAtSettlements)
      const withdrawalRequestedAmount = (
        withdrawRequest?.account.requestedAmount ?? ZERO_BN
      ).sub(withdrawRequest?.account.withdrawnAmount ?? ZERO_BN)
      const amountActive = amountFundedAtBond.sub(withdrawalRequestedAmount)

      let amountToWithdraw: BN
      if (withdrawalRequestedAmount.isZero()) {
        // withdraw request does not exist or or all requested is already withdrawn
        amountToWithdraw = ZERO_BN
      } else if (amountFundedAtBond.lt(withdrawalRequestedAmount)) {
        // requested amount is greater than what is currently available for withdrawal
        //  we can withdraw ony what is available in the bond
        amountToWithdraw = amountFundedAtBond
      } else {
        // requested amount is less than what is currently available
        //   we can withdraw the whole amount of the request
        amountToWithdraw = withdrawalRequestedAmount
      }
      let epochsToElapseToWithdraw: BN | undefined = undefined
      if (
        withdrawRequest !== undefined &&
        currentEpoch.lte(
          withdrawRequest.account.epoch.add(withdrawLockupEpochs),
        )
      ) {
        // withdraw request is locked as withdrawLockupEpochs have not elapsed yet
        epochsToElapseToWithdraw = withdrawRequest.account.epoch
          .add(withdrawLockupEpochs)
          .addn(1)
          .sub(currentEpoch)
      }

      return {
        bondAccount: new PublicKey(bondAccount),
        voteAccount,
        amountOwned,
        amountActive,
        amountFundable: calculateFundableAmount(
          bondFunded,
          configData.minimumStakeLamports,
        ),
        numberActiveStakeAccounts: bondFunded.length,
        amountAtSettlements,
        numberSettlementStakeAccounts: settlementFunded.length,
        amountToWithdraw,
        epochsToElapseToWithdraw,
        withdrawRequest,
        amountFundedAtBond,
        bondFundedStakeAccounts: bondFunded,
        settlementFundedStakeAccounts: settlementFunded,
      }
    },
  )
}

/* eslint-disable @typescript-eslint/no-unsafe-return, @typescript-eslint/no-unsafe-assignment, @typescript-eslint/no-unsafe-call, @typescript-eslint/no-unsafe-member-access */
function groupByVoter(
  stakeAccounts: ProgramAccountInfo<StakeAccountParsed>[],
): Map<string, ProgramAccountInfo<StakeAccountParsed>[]> {
  // group by vote account
  return stakeAccounts.reduce((acc, obj) => {
    assert(
      obj.account.data.voter !== null,
      'voter is known here, has to be filtered from functions above',
    )
    const voter = obj.account.data.voter
    const stakeAccounts = acc.get(voter.toBase58())
    if (stakeAccounts === undefined) {
      acc.set(voter.toBase58(), [obj])
    } else {
      stakeAccounts.push(obj)
    }
    return acc
  }, new Map())
}

function mapAccountInfoToProgramAccount<T>(
  program: ValidatorBondsProgram,
  accountInfo: AccountInfo<Buffer> | null,
  publicKey: PublicKey,
  programAccountName: string,
): ProgramAccountWithInfoNullable<T> {
  return {
    publicKey,
    account: accountInfo
      ? program.coder.accounts.decode<T>(programAccountName, accountInfo.data)
      : null,
    accountInfo,
  }
}

async function getMultiAccounts({
  program,
  addresses,
}: {
  program: ValidatorBondsProgram
  addresses: PublicKey[]
}): Promise<ProgramAccountInfoNullable<Buffer>[]> {
  const foundAccounts: ProgramAccountInfoNullable<Buffer>[] = []
  if (addresses.length === 1) {
    const [address] = addresses
    if (address === undefined) {
      return foundAccounts
    }
    const accountNullable: ProgramAccountInfoNullable<Buffer> = {
      publicKey: address,
      account: await program.provider.connection.getAccountInfo(address),
    }
    foundAccounts.push(accountNullable)
  } else if (addresses.length > 1) {
    foundAccounts.push(
      ...(await getMultipleAccounts({
        connection: program.provider.connection,
        addresses,
      })),
    )
  }
  return foundAccounts
}
