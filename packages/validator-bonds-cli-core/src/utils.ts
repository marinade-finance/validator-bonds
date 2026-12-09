import assert from 'assert'

import { CliCommandError } from '@marinade.finance/cli-common'
import {
  formatLamportsAsSol,
  logDebug,
  logInfo,
} from '@marinade.finance/ts-common'
import {
  bondAddress,
  deserializeStakeState,
  Errors,
  MARINADE_CONFIG_ADDRESS,
  withdrawRequestAddress,
} from '@marinade.finance/validator-bonds-sdk'
import { findVoteAccountByIdentity } from '@marinade.finance/validator-bonds-sdk'
import {
  programAccountInfo,
  getVoteAccountFromData,
  ExecutionError,
  U64_MAX,
  executeTx,
  splitAndExecuteTx,
} from '@marinade.finance/web3js-1x'
import {
  PublicKey,
  SendTransactionError,
  StakeProgram,
  SystemProgram,
} from '@solana/web3.js'
import BN from 'bn.js'

import { recordTxSignature } from './cliUsage'
import { getCliContext } from './context'
import { resolveRpcEndpoint, translateKnownError } from './errorTranslators'

import type { VoteAccountShow } from './commands'
import type { LoggerPlaceholder } from '@marinade.finance/ts-common'
import type {
  Bond,
  ValidatorBondsProgram,
  WithdrawRequest,
} from '@marinade.finance/validator-bonds-sdk'
import type {
  ProgramAccountInfo,
  ExecuteTxParams,
  ExecuteTxReturn,
  ExecuteTxReturnExecuted,
  SplitAndExecuteTxData,
} from '@marinade.finance/web3js-1x'
import type { AccountInfo, Connection } from '@solana/web3.js'

/**
 * Expecting the provided address is a bond or vote account,
 * returns the account info of the (derived) bond account.
 */
export async function getBondFromAddress({
  address,
  program,
  logger,
  config,
}: {
  program: ValidatorBondsProgram
  address: PublicKey | ProgramAccountInfo<Buffer>
  logger: LoggerPlaceholder
  config: PublicKey | undefined
}): Promise<ProgramAccountInfo<Bond>> {
  let accountInfo: AccountInfo<Buffer> | null
  // eslint-disable-next-line @typescript-eslint/no-unnecessary-condition -- duck-type fallback: catches a PublicKey from another web3.js copy, and a base58 string/Buffer from an untyped caller, which `new PublicKey` below then normalizes
  if (address instanceof PublicKey || address.publicKey === undefined) {
    address = new PublicKey(address)
    accountInfo = await program.provider.connection.getAccountInfo(address)
  } else {
    accountInfo = address.account
    address = address.publicKey
  }

  // Let's consider this could be a validator identity account
  let voteAccountAddress: PublicKey | null = null
  if (
    accountInfo === null || // no account exists at the address
    accountInfo.owner.equals(SystemProgram.programId)
  ) {
    const voteAccount = await findVoteAccountByIdentity({
      connection: program.provider.connection,
      identity: address,
    })
    if (voteAccount === undefined) {
      throw new CliCommandError({
        valueName: '[account address]',
        value: address.toBase58(),
        msg: 'Provided address is neither a bond, vote account, withdraw request, stake account nor validator identity',
      })
    }
    logInfo(
      logger,
      `Address ${address.toBase58()} is a VALIDATOR IDENTITY account. ` +
        `Using the vote account ${voteAccount.publicKey.toBase58()} to show bond data.`,
    )
    voteAccountAddress = voteAccount.publicKey
    accountInfo = voteAccount.account
  } else {
    voteAccountAddress = isVoteAccount({
      address,
      accountInfo,
      logger,
    })
  }

  if (voteAccountAddress === null) {
    // it could be withdraw request address or bond, let's try to decode it as withdraw request
    let withdrawRequestData: WithdrawRequest | undefined = undefined
    const withdrawRequestAddress = address
    try {
      withdrawRequestData = decodeWithdrawRequest({ program, accountInfo })
      address = withdrawRequestData.bond
    } catch (e) {
      logger.debug(
        `Failed to decode account ${address.toBase58()} as withdraw request`,
        e,
      )
    }
    // we found the provided address as the withdraw request, let's check the bond account
    if (withdrawRequestData !== undefined) {
      const bondAccountInfo =
        await program.provider.connection.getAccountInfo(address)
      if (bondAccountInfo === null) {
        throw new CliCommandError({
          valueName: '[withdraw request address]|[bond address]',
          value: `${withdrawRequestAddress.toBase58()}|${address.toBase58()}`,
          msg: 'Bond account address taken from provided withdraw request was not found',
        })
      }
      accountInfo = bondAccountInfo
    }
  }

  // Let's check if provided account is a stake account, if so using delegated vote account
  if (accountInfo.owner.equals(StakeProgram.programId)) {
    let isStakeAccountError = false
    try {
      const stakeAccountData = deserializeStakeState(accountInfo.data)
      voteAccountAddress =
        stakeAccountData.Stake?.stake.delegation.voterPubkey || null
      if (voteAccountAddress !== null) {
        logInfo(
          logger,
          `Address ${address.toBase58()} is a STAKE ACCOUNT delegated to vote account ` +
            `${voteAccountAddress.toBase58()}. Using the vote account to show bond data.`,
        )
      } else {
        isStakeAccountError = true
      }
    } catch (_e) {
      isStakeAccountError = true
    }
    if (isStakeAccountError) {
      throw new CliCommandError({
        valueName: '[stake account address]',
        value: address.toBase58(),
        msg:
          'Provided address is a stake account but it is not delegated or cannot be deserialized. ' +
          'Please provide a bond account or vote account to fetch bond data.',
      })
    }
  }

  // If the address is a vote account, derive the bond account address from it
  if (voteAccountAddress !== null) {
    if (config === undefined) {
      logDebug(
        logger,
        'getBondFromAddress SDK: config is not provided, using default config address: ' +
          MARINADE_CONFIG_ADDRESS.toBase58(),
      )
      config = MARINADE_CONFIG_ADDRESS
    }
    ;({ program } = getCliContext())
    ;[address] = bondAddress(config, voteAccountAddress, program.programId)
    const bondAccountInfo =
      await program.provider.connection.getAccountInfo(address)
    if (bondAccountInfo === null) {
      throw new CliCommandError({
        valueName: '[vote account address]|[bond address]',
        value: `${voteAccountAddress.toBase58()}|${address.toBase58()}`,
        msg: 'Bond account address derived from provided vote account was not found',
      })
    }
    accountInfo = bondAccountInfo
  }

  // eslint-disable-next-line @typescript-eslint/no-unnecessary-condition -- safeguard kept deliberately; narrowing proves non-null but a lying input type must not reach the decode
  if (accountInfo === null) {
    throw new CliCommandError({
      valueName: '[address]',
      value: address.toBase58(),
      msg: 'Address is neither a vote account nor a bond account',
    })
  }

  // Decode data from the account info
  try {
    const bondData = program.coder.accounts.decode<Bond>(
      'bond',
      accountInfo.data,
    )
    return programAccountInfo(address, accountInfo, bondData)
  } catch (e) {
    throw new CliCommandError({
      valueName: '[address]',
      value: address.toBase58(),
      msg: 'Failed to decode the address as bond account data. It is not a bond, vote, identity or withdraw account.',
      cause: e as Error,
    })
  }
}

/**
 * Check if the address and data is a vote account
 */
function isVoteAccount({
  address,
  accountInfo,
  logger,
}: {
  address: PublicKey
  accountInfo: AccountInfo<Buffer>
  logger: LoggerPlaceholder
}) {
  // Check if the address is a vote account
  let voteAccountAddress = null
  try {
    const voteAccount = getVoteAccountFromData(address, accountInfo)
    voteAccountAddress = voteAccount.publicKey
  } catch (e) {
    // Ignore error, we will try to fetch the address as the bond account data
    logger.debug(
      'Address is not a vote account, considering being it a bond',
      e,
    )
  }
  return voteAccountAddress
}

/**
 * Check if the address and data is a withdraw request.
 * If not throwing exception, returns the withdraw request data.
 */
function decodeWithdrawRequest({
  program,
  accountInfo,
}: {
  program: ValidatorBondsProgram
  accountInfo: AccountInfo<Buffer>
}): WithdrawRequest {
  return program.coder.accounts.decode<WithdrawRequest>(
    'withdrawRequest',
    accountInfo.data,
  )
}

/**
 * Expecting the provided address is a withdraw request or bond or vote account,
 * returns the account info of the (derived) bond account.
 */
export async function getWithdrawRequestFromAddress({
  address,
  program,
  logger,
  config,
}: {
  program: ValidatorBondsProgram
  address: PublicKey
  logger: LoggerPlaceholder
  config: PublicKey | undefined
}): Promise<ProgramAccountInfo<WithdrawRequest>> {
  let accountInfo: AccountInfo<Buffer> = await checkAccountExistence(
    program.provider.connection,
    address,
    'type of voteAccount or bond or withdrawRequest',
  )

  try {
    const withdrawRequestData = decodeWithdrawRequest({ program, accountInfo })
    return programAccountInfo(address, accountInfo, withdrawRequestData)
  } catch (e) {
    logger.debug(
      `Failed to decode account ${address.toBase58()} as withdraw request`,
      e,
    )
  }

  let bondAccountAddress = address
  let voteAccountAddress = isVoteAccount({
    address,
    accountInfo,
    logger,
  })

  if (
    voteAccountAddress === null &&
    accountInfo.owner.equals(StakeProgram.programId)
  ) {
    try {
      const stakeAccountData = deserializeStakeState(accountInfo.data)
      voteAccountAddress =
        stakeAccountData.Stake?.stake.delegation.voterPubkey ?? null
      if (voteAccountAddress !== null) {
        logInfo(
          logger,
          `Address ${address.toBase58()} is a STAKE ACCOUNT delegated to vote account ` +
            `${voteAccountAddress.toBase58()}. Using the vote account to get the withdraw request data.`,
        )
      }
    } catch (e) {
      logger.debug(
        `Failed to decode account ${address.toBase58()} as stake account`,
        e,
      )
    }
  }

  if (voteAccountAddress !== null) {
    if (config === undefined) {
      logDebug(
        logger,
        'getWithdrawRequestAddress SDK: config is not provided, using default config address: ' +
          MARINADE_CONFIG_ADDRESS.toBase58(),
      )
      config = MARINADE_CONFIG_ADDRESS
    }
    ;[bondAccountAddress] = bondAddress(
      config,
      voteAccountAddress,
      program.programId,
    )
  } else {
    // expecting it's not a vote account but an address belonging to the bond contract
    ;({ program } = getCliContext())
  }

  ;[address] = withdrawRequestAddress(bondAccountAddress, program.programId)

  accountInfo = await checkAccountExistence(
    program.provider.connection,
    address,
    `WithdrawRequest generated from bond address ${bondAccountAddress.toBase58()} does not exist`,
  )

  // final decoding of withdraw request account from account info
  // Decode data from the account info
  try {
    const withdrawRequestData = program.coder.accounts.decode<WithdrawRequest>(
      'withdrawRequest',
      accountInfo.data,
    )
    return programAccountInfo(address, accountInfo, withdrawRequestData)
  } catch (e) {
    throw new CliCommandError({
      valueName: '[address]',
      value: address.toBase58(),
      msg: 'Failed to fetch withdraw request account data',
      cause: e as Error,
    })
  }
}

/**
 * Refuses a bond that belongs to another config than the one the command works with.
 * @param expectedConfig the --config value; the Marinade bidding config when undefined
 * @throws CliCommandError when the bond's config differs
 */
export function assertBondConfig({
  bondAccount,
  bondConfig,
  expectedConfig,
}: {
  bondAccount: PublicKey
  bondConfig: PublicKey
  expectedConfig: PublicKey | undefined
}): void {
  const expected = expectedConfig ?? MARINADE_CONFIG_ADDRESS
  if (!bondConfig.equals(expected)) {
    throw new CliCommandError({
      valueName: '[address]',
      value: bondAccount.toBase58(),
      msg:
        `Bond belongs to config ${bondConfig.toBase58()}, not to the expected config ` +
        `${expected.toBase58()}. To fund a bond of another config, pass --config ${bondConfig.toBase58()} ` +
        'where the CLI has that option, or use the CLI of that config.',
    })
  }
}

export function formatToSolWithAll(value: BN | number | bigint): string {
  return new BN(value.toString()).eq(U64_MAX) ? '<ALL>' : formatToSol(value)
}

export function formatToSol(value: BN | number | bigint): string {
  return `${formatLamportsAsSol(value.toString())} ${formatUnit(value, 'SOL')}`
}

export function formatUnit(value: BN | number | bigint, unit: string): string {
  value = new BN(value.toString())
  if (value.eq(new BN(0)) || value.eq(new BN(1))) {
    return unit
  } else {
    return unit + 's'
  }
}

async function checkAccountExistence(
  connection: Connection,
  address: PublicKey,
  errorMsg: string,
): Promise<AccountInfo<Buffer>> {
  const accountInfo = await connection.getAccountInfo(address)
  if (accountInfo === null) {
    throw new CliCommandError({
      valueName: '[address]',
      value: address.toBase58(),
      msg:
        `Address does not exist on-chain (RPC endpoint: ${connection.rpcEndpoint}): ` +
        errorMsg,
    })
  }
  return accountInfo
}

// Something wrong happened during the execution of the transaction.
// Checking the error comes through web3js-1x with an expected anchor error.
export function isExpectedAnchorTransactionError(
  err: unknown,
  anchorErrMsg: string,
) {
  if (err instanceof ExecutionError) {
    if (err.cause instanceof SendTransactionError) {
      const sendTransactionError = err.cause
      const parsedCustomError =
        sendTransactionError.transactionError.message.match(
          /custom program error: 0x([0-9a-fA-F]+)/,
        ) ?? null
      const decimalValue =
        parsedCustomError !== null && parsedCustomError[1]
          ? parseInt(parsedCustomError[1], 16)
          : null
      if (decimalValue !== null) {
        const anchorErrorMessage = Errors.get(decimalValue)
        if (anchorErrorMessage !== undefined) {
          if (
            anchorErrorMessage
              .toLocaleLowerCase()
              .includes(anchorErrMsg.toLocaleLowerCase())
          ) {
            return true
          }
        }
      }
    }
  }
  return false
}

/**
 * Generic HTTP error formatting for CLI error messages.
 * Works with any error that exposes status/response properties
 * (e.g., NetworkError from ts-subscription-client).
 */
export function formatHttpError(
  e: unknown,
  apiUrl: string,
): string | undefined {
  if (!(e instanceof Error)) return undefined
  const status = 'status' in e ? (e as { status: number }).status : undefined
  const response =
    'response' in e ? (e as { response: unknown }).response : undefined
  if (!status) {
    return `Cannot reach service at ${apiUrl}: ${e.message}`
  }
  const serverMessage = parseResponseMessage(response)
  return serverMessage
    ? `${serverMessage} (HTTP ${status} from ${apiUrl})`
    : `HTTP ${status} from ${apiUrl}: ${e.message}`
}

function parseResponseMessage(response: unknown): string | undefined {
  if (response == null) return undefined

  // If response is already an object, extract message directly
  if (typeof response === 'object') {
    const msg = (response as Record<string, unknown>).message
    if (typeof msg === 'string') return msg
    if (Array.isArray(msg))
      return msg.filter((m): m is string => typeof m === 'string').join('; ')
    return undefined
  }

  if (typeof response !== 'string') return undefined
  try {
    const parsed = JSON.parse(response) as Record<string, unknown>
    const msg = parsed.message
    if (typeof msg === 'string') return msg
    if (Array.isArray(msg))
      return msg.filter((m): m is string => typeof m === 'string').join('; ')
  } catch {
    // response is not JSON, return truncated text
    if (response.length > 0) return response.substring(0, 500)
  }
  return undefined
}

export function toBN(value: string): BN {
  return new BN(value.replace(/_/g, ''), 10)
}

export async function loadTestingVoteAccount(
  connection: Connection,
  voteAccount: PublicKey,
): Promise<VoteAccountShow> {
  const voteAccountInfo = await connection.getAccountInfo(voteAccount)
  assert(voteAccountInfo !== null, 'Vote account not found')
  const voteAccountData = getVoteAccountFromData(voteAccount, voteAccountInfo)
    .account.data
  return {
    nodePubkey: voteAccountData.nodePubkey,
    authorizedWithdrawer: voteAccountData.authorizedWithdrawer,
    commission: voteAccountData.commission,
  }
}

// `--simulate`/`--print-only` runs reach the same success logging as a sent transaction
export function txOutcomeMessage(dryRun: boolean, message: string): string {
  return dryRun ? `DRY RUN (nothing sent on-chain): ${message}` : message
}

export async function executeTxHandleErrors(
  args: ExecuteTxParams,
): Promise<ExecuteTxReturn> {
  try {
    // executeTx's ExecuteTxParams overload claims ExecuteTxReturnExecuted, but printOnly returns undefined
    const result = (await executeTx(args)) as ExecuteTxReturn
    if (result && 'signature' in result && result.signature) {
      recordTxSignature(result.signature)
    }
    return result
  } catch (err) {
    throw translateKnownError(err, {
      txArgs: args,
      rpcEndpoint: resolveRpcEndpoint(args.connection),
    })
  }
}

export async function splitAndExecuteTxHandleErrors(
  args: ExecuteTxParams,
): Promise<(ExecuteTxReturnExecuted & SplitAndExecuteTxData)[]> {
  try {
    const results = await splitAndExecuteTx(args)
    for (const entry of results) {
      if (entry.signature) {
        recordTxSignature(entry.signature)
      }
    }
    return results
  } catch (err) {
    throw translateKnownError(err, {
      txArgs: args,
      rpcEndpoint: resolveRpcEndpoint(args.connection),
    })
  }
}
