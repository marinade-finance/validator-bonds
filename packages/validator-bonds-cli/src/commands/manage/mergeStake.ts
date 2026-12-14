import { CliCommandError } from '@marinade.finance/cli-common'
import {
  computeUnitLimitOption,
  executeTxHandleErrors,
  getCliContext,
  txOutcomeMessage,
} from '@marinade.finance/validator-bonds-cli-core'
import { MERGE_STAKE_LIMIT_UNITS } from '@marinade.finance/validator-bonds-cli-core'
import {
  MARINADE_CONFIG_ADDRESS,
  mergeStakeInstruction,
} from '@marinade.finance/validator-bonds-sdk'
import { parsePubkey, transaction } from '@marinade.finance/web3js-1x'
import { PublicKey } from '@solana/web3.js'

import type { Wallet } from '@marinade.finance/web3js-1x'
import type { Signer } from '@solana/web3.js'
import type { Command } from 'commander'

export function installStakeMerge(program: Command) {
  program
    .command('merge-stake')
    .description('Merging stake accounts belonging to validator bonds program.')
    .requiredOption(
      '--source <pubkey>',
      'Source stake account address to be merged from. ' +
        'This account will be drained and closed.',
      parsePubkey,
    )
    .requiredOption(
      '--destination <pubkey>',
      'Destination stake account address to be merged to. ' +
        'This account will be loaded with SOLs from --source. ' +
        'It has to hold at least as many lamports as --source.',
      parsePubkey,
    )
    .option(
      '--config <pubkey>',
      'Config account address used to derive stake accounts authority ' +
        'related to the validator bonds program instance.' +
        `(default: ${MARINADE_CONFIG_ADDRESS.toBase58()})`,
      parsePubkey,
    )
    .option(
      '--settlement <pubkey>',
      'Settlement account address used to derive stake accounts authority. (default: not used)',
      parsePubkey,
    )
    .addOption(computeUnitLimitOption(MERGE_STAKE_LIMIT_UNITS))
    .action(
      async ({
        source,
        destination,
        config,
        settlement,
        computeUnitLimit,
      }: {
        source: Promise<PublicKey>
        destination: Promise<PublicKey>
        config?: Promise<PublicKey>
        settlement?: Promise<PublicKey>
        computeUnitLimit: number
      }) => {
        await manageMerge({
          source: await source,
          destination: await destination,
          config: (await config) ?? MARINADE_CONFIG_ADDRESS,
          settlement: await settlement,
          computeUnitLimit,
        })
      },
    )
}

async function manageMerge({
  source,
  destination,
  config,
  settlement = PublicKey.default,
  computeUnitLimit,
}: {
  source: PublicKey
  destination: PublicKey
  config: PublicKey
  settlement?: PublicKey
  computeUnitLimit: number
}) {
  const {
    program,
    provider,
    logger,
    computeUnitPrice,
    simulate,
    printOnly,
    wallet,
    confirmationFinality,
    confirmWaitTime,
    skipPreflight,
  } = getCliContext()

  const [sourceInfo, destinationInfo] =
    await provider.connection.getMultipleAccountsInfo([source, destination])
  if (
    sourceInfo &&
    destinationInfo &&
    destinationInfo.lamports < sourceInfo.lamports
  ) {
    throw new CliCommandError({
      msg:
        `Destination stake account ${destination.toBase58()} (${destinationInfo.lamports} lamports) ` +
        `holds fewer lamports than source ${source.toBase58()} (${sourceInfo.lamports} lamports), ` +
        'swap --source and --destination',
    })
  }

  const tx = await transaction(provider)
  const signers: (Signer | Wallet)[] = [wallet]

  const { instruction } = await mergeStakeInstruction({
    program,
    sourceStakeAccount: source,
    destinationStakeAccount: destination,
    configAccount: config,
    settlementAccount: settlement,
  })
  tx.add(instruction)

  await executeTxHandleErrors({
    connection: provider.connection,
    transaction: tx,
    errMessage:
      'Failed to create merge stake accounts ' +
      `[source: ${source.toBase58()}, destination: ${destination.toBase58()}]`,
    signers,
    logger,
    computeUnitLimit,
    computeUnitPrice,
    simulate,
    printOnly,
    confirmOpts: confirmationFinality,
    confirmWaitTime,
    sendOpts: { skipPreflight },
  })
  logger.info(
    txOutcomeMessage(
      simulate || printOnly,
      `Stake account ${source.toBase58()} successfully merged to ${destination.toBase58()}`,
    ),
  )
}
