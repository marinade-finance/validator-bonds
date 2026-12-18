import { getContext, lamportsToSol } from '@marinade.finance/ts-common'
import { Option } from 'commander'

import { addStoreOptions } from './options'
import { logResolvedConfig, parseConfig, parseSolToLamports } from '../config'
import {
  ALLOWED_STAKE_PER_BOND_RATIO,
  DEFAULT_MIN_BOND_BALANCE_SOL,
  evaluateInstitutionalDeltas,
  institutionalValidatorToState,
} from '../evaluate-institutional-deltas'
import {
  diffProjectedPenalties,
  evaluateProjectedDeltas,
  projectVatPenalty,
} from '../penalty-projections'
import { runEventingPipeline, type PipelineHandlers } from '../pipeline'
import { runInstitutional } from '../run-institutional'
import { fetchVatForecastOrNull } from '../vat-forecast'

import type { Projection } from '../penalty-projections'
import type { InstitutionalValidatorData } from '../types'
import type { VatForecast } from '../vat-forecast'
import type { LoggerWrapper } from '@marinade.finance/ts-common'
import type { Command } from 'commander'

export function installInstitutional(program: Command) {
  addStoreOptions(
    program
      .command('institutional')
      .description('Run eventing for institutional bond type'),
  )
    .addOption(
      new Option(
        '--institutional-api-url <url>',
        'Institutional staking API base URL',
      )
        .env('INSTITUTIONAL_API_URL')
        .default('https://institutional-staking.marinade.finance'),
    )
    .addOption(
      new Option(
        '--min-bond-balance-sol <sol>',
        'Minimum Select bond balance in SOL required from every validator with institutional stake, ' +
          'whatever the stake/2000 ratio says: each open settlement locks about 1 SOL of the bond',
      )
        .env('MIN_BOND_BALANCE_SOL')
        .argParser(value => value.trim() || DEFAULT_MIN_BOND_BALANCE_SOL)
        .default(DEFAULT_MIN_BOND_BALANCE_SOL),
    )
    .action(manageInstitutional)
}

async function manageInstitutional(opts: Record<string, unknown>) {
  const { logger } = getContext()
  const config = parseConfig(opts)
  const bondType = 'institutional'
  const minBondLamports = parseSolToLamports(
    '--min-bond-balance-sol',
    String(opts.minBondBalanceSol),
  )

  logResolvedConfig(logger, config)
  logger.info(
    `Required Select bond: max(stake / ${ALLOWED_STAKE_PER_BOND_RATIO}, ${lamportsToSol(minBondLamports).toString()} SOL)`,
  )

  const { validators, epoch } = await runInstitutional(config, logger)
  const vat = await fetchVatForecastOrNull(config.validatorsApiUrl, logger)

  await runEventingPipeline({
    bondType,
    config,
    logger,
    validators,
    epoch,
    voteAccountOf: v => v.voteAccount,
    ...institutionalHandlers(vat, logger, minBondLamports),
  })
}

export function institutionalHandlers(
  vat: VatForecast | null,
  logger: LoggerWrapper,
  minBondLamports: bigint,
): PipelineHandlers<InstitutionalValidatorData> {
  // The institutional API reports the last closed epoch; the VAT verdict is of the running one.
  const projectionOf = (v: InstitutionalValidatorData): Projection => ({
    sam: null,
    vat: vat
      ? projectVatPenalty(
          vat,
          v.voteAccount,
          lamportsToSol(v.institutionalStakeLamports).toNumber(),
          'institutional',
          vat.epoch,
        )
      : null,
  })
  const forEpochOf = (epoch: number) => (vat?.epoch ?? epoch) + 1
  return {
    evaluate: (vals, previousState, ep) => [
      ...evaluateInstitutionalDeltas(
        vals,
        previousState,
        ep,
        logger,
        minBondLamports,
      ),
      ...evaluateProjectedDeltas(
        vals,
        previousState,
        ep,
        forEpochOf(ep),
        'institutional',
        v => v.voteAccount,
        v => v.bondPubkey,
        projectionOf,
      ),
    ],
    toState: (v, ep, prev) => ({
      ...institutionalValidatorToState(v, ep, minBondLamports),
      projected_penalties: diffProjectedPenalties(
        prev?.projected_penalties,
        projectionOf(v),
        forEpochOf(ep),
        v.voteAccount,
      ).next,
    }),
  }
}
