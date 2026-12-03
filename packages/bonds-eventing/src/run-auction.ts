import {
  DsSamSDK,
  type DsSamConfig,
  type AuctionResult,
  type AuctionValidator,
  InputsSource,
  loadSamConfig,
} from '@marinade.finance/ds-sam-sdk'

import { fetchJson } from './fetch-json'
import { toLamports } from './run-institutional'

import type { AuctionMeta } from './calc-relay'
import type { EventingConfig } from './types'
import type { LoggerWrapper } from '@marinade.finance/ts-common'

export async function runAuction(
  config: EventingConfig,
  logger: LoggerWrapper,
): Promise<{
  validators: AuctionValidator[]
  epoch: number
  meta: AuctionMeta
}> {
  const productionConfig = await loadSamConfig()

  const sdkConfig: DsSamConfig = {
    ...productionConfig,
    bondsApiBaseUrl: config.bondsApiUrl,
    validatorsApiBaseUrl: config.validatorsApiUrl,
    scoringApiBaseUrl: config.scoringApiUrl,
    tvlInfoApiBaseUrl: config.tvlApiUrl,
  }

  if (config.cacheInputs) {
    sdkConfig.inputsSource = InputsSource.APIS
    sdkConfig.cacheInputs = true
    sdkConfig.inputsCacheDirPath = config.cacheInputs
  }

  logger.info('Running auction simulation via DsSamSDK...')
  const sdk = new DsSamSDK(sdkConfig)
  const result: AuctionResult = await sdk.run()

  const validators = result.auctionData.validators
  const epoch = result.auctionData.epoch

  logger.info(
    `Auction simulation complete: ${validators.length} validators, epoch ${epoch}, winningPmpe=${result.winningTotalPmpe}`,
  )

  return {
    validators,
    epoch,
    meta: {
      ...sdkConfig,
      epoch,
      winningTotalPmpe: result.winningTotalPmpe,
      marinadeSamTvlSol: result.auctionData.stakeAmounts.marinadeSamTvlSol,
      blacklist: [...result.auctionData.blacklist],
    },
  }
}

export async function fetchBiddingFundable(
  bondsApiUrl: string,
): Promise<Map<string, bigint | null>> {
  const { bonds } = await fetchJson<{
    bonds: { vote_account: string; fundable_amount?: number | null }[]
  }>(`${bondsApiUrl}/bonds/bidding`)
  return new Map(
    bonds.map(bond => [
      bond.vote_account,
      bond.fundable_amount == null ? null : toLamports(bond.fundable_amount),
    ]),
  )
}
