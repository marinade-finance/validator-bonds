import { type AuctionValidator } from '@marinade.finance/ds-sam-sdk'
import {
  lamportsToSol,
  pmpeToSol,
  solToLamports as decimalSolToLamports,
  type LoggerWrapper,
} from '@marinade.finance/ts-common'
import {
  bondAddress,
  MARINADE_CONFIG_ADDRESS,
  MARINADE_INSTITUTIONAL_CONFIG_ADDRESS,
} from '@marinade.finance/validator-bonds-sdk'
import { PublicKey } from '@solana/web3.js'

import { toCalcValidator } from './calc-relay'

import type {
  BondType,
  BondsEventV1,
  ValidatorState,
  FirstSeenDetails,
  ValidatorDelistedDetails,
  AuctionEnteredDetails,
  AuctionExitedDetails,
  CapChangedDetails,
  BondUnderfundedChangeDetailsWithFundable,
  BondBalanceChangeDetails,
  SamEligibleChangeDetails,
  SettlementAppliedDetails,
  PenaltyExpectedDetails,
  ExpectedPenaltiesState,
  ExpectedPenaltyKind,
} from './types'

export function solToLamports(sol: number | null | undefined): bigint {
  if (sol === null || sol === undefined || !isFinite(sol)) return 0n
  return decimalSolToLamports(sol)
}

/**
 * Coerce a possibly-non-finite number to a fallback. The DS SAM SDK
 * initializes several validator aggregate fields to `NaN` (see
 * `validatorAggDefaults()` in ds-sam-sdk) and only fills them in for
 * eligible validators. `value ?? 0` does NOT catch NaN, so any NaN that
 * leaks into an event payload makes slonik's `sql.jsonb` throw
 * `JSON payload cannot be stringified.` (safe-stable-stringify strict mode).
 */
export function finiteOr(
  value: number | null | undefined,
  fallback: number,
): number {
  return value == null || !isFinite(value) ? fallback : value
}

/**
 * Round bondGoodForNEpochs to 2 decimal places to avoid float jitter.
 * The SDK computes this as a division (bondBalanceForBids / epochCostSol)
 * which can produce slightly different floats between runs even when
 * the underlying values haven't meaningfully changed.
 */
function roundEpochs(value: number | null | undefined): number | null {
  if (value === null || value === undefined || !isFinite(value)) return null
  return Math.round(value * 100) / 100
}

// User-facing SOL formatter: cap to 4 decimals, trim trailing zeros.
export function fmtSol(value: number | null): string {
  if (value === null || !isFinite(value)) return 'unknown'
  return Number(value.toFixed(4)).toString()
}

function fmtEpochs(value: number | null): string {
  if (value === null) return 'unknown'
  return value.toString()
}

function fmtSigned(delta: number): string {
  const rounded = Number(delta.toFixed(4))
  return (rounded >= 0 ? '+' : '') + rounded.toString()
}

/**
 * Build the user-facing message for bond_underfunded_change. Combines
 * coverage and top-up deltas into a single sentence so operators see both
 * dimensions in one alert. When `newlyKnown` is set the message reports
 * only coverage, since previous deficit context isn't meaningful.
 */
function buildUnderfundedMessage(
  voteAccount: string,
  prevEpochs: number | null,
  currEpochs: number | null,
  prevDeficitSol: number | null,
  currDeficitSol: number | null,
  newlyKnown: boolean,
  balances: { active: number; fundable: number; required: number } | null,
): string {
  if (newlyKnown && currEpochs !== null) {
    return (
      `Validator ${voteAccount} bond coverage is now ` +
      `${fmtEpochs(currEpochs)} epochs (was unknown).`
    )
  }
  const parts: string[] = []
  if (prevEpochs !== null && currEpochs !== null) {
    parts.push(
      `coverage ${fmtEpochs(prevEpochs)} → ${fmtEpochs(currEpochs)} epochs ` +
        `(Δ ${fmtSigned(currEpochs - prevEpochs)})`,
    )
  } else if (currEpochs !== null) {
    parts.push(`coverage ${fmtEpochs(currEpochs)} epochs`)
  }
  if (prevDeficitSol !== null && currDeficitSol !== null) {
    parts.push(
      `top-up needed ${fmtSol(prevDeficitSol)} → ${fmtSol(currDeficitSol)} SOL ` +
        `(Δ ${fmtSigned(currDeficitSol - prevDeficitSol)})`,
    )
  } else if (currDeficitSol !== null) {
    parts.push(`top-up needed ${fmtSol(currDeficitSol)} SOL`)
  }
  const body =
    parts.length > 0 ? parts.join(', ') : 'underfunding state changed'
  const amounts = balances
    ? ` Active balance ${fmtSol(balances.active)} SOL, ` +
      `fundable balance ${fmtSol(balances.fundable)} SOL, ` +
      `required ${fmtSol(balances.required)} SOL.`
    : ''
  return `Validator ${voteAccount} bond ${body}.${amounts}`
}

export function configAddressForBondType(bondType: BondType): PublicKey {
  switch (bondType) {
    case 'bidding':
      return MARINADE_CONFIG_ADDRESS
    case 'institutional':
      return MARINADE_INSTITUTIONAL_CONFIG_ADDRESS
    default: {
      const exhaustiveCheck: never = bondType
      throw new Error(`Unknown bond type: ${String(exhaustiveCheck)}`)
    }
  }
}

function isInAuction(v: AuctionValidator): boolean {
  return v.auctionStake.marinadeSamTargetSol > 0
}

/**
 * Build the user-facing message for a penalty_expected event from the
 * four possible charge components. Terminology:
 *  - bid_too_low / blacklist   → "penalty" (punishment for validator behavior)
 *  - bond_risk_fee             → "fee"     (cost of carrying risk)
 *  - activating_stake_fee      → "fee"     (separate from bond-side total)
 * Single bond-side component   → dedicated one-liner, no redundant total.
 * Multiple bond-side components → "charges totaling X SOL … : a, b, c.".
 * Activating-stake fee present → separate trailing sentence.
 */
function buildPenaltyExpectedMessage(
  voteAccount: string,
  penalties: {
    total: number
    bidTooLow: number
    blacklist: number
    bondRiskFee: number
  },
  activatingStakeFee: number,
): string {
  const components: string[] = []
  if (penalties.bidTooLow > 0) {
    components.push(`bid-too-low penalty ${penalties.bidTooLow.toFixed(4)} SOL`)
  }
  if (penalties.blacklist > 0) {
    components.push(`blacklist penalty ${penalties.blacklist.toFixed(4)} SOL`)
  }
  if (penalties.bondRiskFee > 0) {
    components.push(`bond risk fee ${penalties.bondRiskFee.toFixed(4)} SOL`)
  }

  let bondSideSentence: string | null = null
  if (components.length === 1) {
    bondSideSentence = `Validator ${voteAccount} is predicted to incur a ${components[0]} this epoch.`
  } else if (components.length >= 2) {
    bondSideSentence =
      `Validator ${voteAccount} is predicted to incur charges totaling ${penalties.total.toFixed(4)} SOL this epoch: ` +
      `${components.join(', ')}.`
  }

  if (activatingStakeFee > 0) {
    const feeSentence =
      bondSideSentence !== null
        ? `In addition, an activating-stake fee of ${activatingStakeFee.toFixed(4)} SOL will be charged (separate from bond penalties).`
        : `Validator ${voteAccount} is predicted to be charged an activating-stake fee of ${activatingStakeFee.toFixed(4)} SOL this epoch (separate from bond penalties).`
    return bondSideSentence !== null
      ? `${bondSideSentence} ${feeSentence}`
      : feeSentence
  }

  // emit condition guarantees at least one of the components > 0
  return bondSideSentence ?? ''
}

function getCapConstraint(v: AuctionValidator): string | null {
  return v.lastCapConstraint?.constraintType ?? null
}

function getCapMarinadeStakeSol(v: AuctionValidator): number | null {
  return v.lastCapConstraint?.marinadeStakeSol ?? null
}

const VALID_CAP_TYPES = new Set([
  'COUNTRY',
  'ASO',
  'VALIDATOR',
  'BOND',
  'WANT',
  'RISK',
])

function asCapType(
  value: string | null,
): CapChangedDetails['current_cap_type'] {
  if (value === null) return null
  return VALID_CAP_TYPES.has(value)
    ? (value as NonNullable<CapChangedDetails['current_cap_type']>)
    : null
}

/**
 * Compute expected penalties from DS SAM auction fields.
 * These are known at auction time, before on-chain settlement.
 *
 * Formula: `pmpe / 1000 * stake` — matches the settlement pipeline
 * (sam_penalties.rs) which uses the same conversion. Note: this differs
 * from `v.values.paidUndelegationSol` which uses `/ winningTotalPmpe`
 * and computes *undelegation amounts*, not *penalty claims*.
 */
function computePenalties(v: AuctionValidator): {
  total: number
  bidTooLow: number
  blacklist: number
  bondRiskFee: number
} {
  const stake = finiteOr(v.marinadeActivatedStakeSol, 0)
  const bidTooLow = pmpeToSol(
    finiteOr(v.revShare.bidTooLowPenaltyPmpe, 0),
    stake,
  ).toNumber()
  const blacklist = pmpeToSol(
    finiteOr(v.revShare.blacklistPenaltyPmpe, 0),
    stake,
  ).toNumber()
  const bondRiskFee = finiteOr(v.values.bondRiskFeeSol, 0)
  return {
    total: bidTooLow + blacklist + bondRiskFee,
    bidTooLow,
    blacklist,
    bondRiskFee,
  }
}

// Shared dust threshold: a sub-dust amount never surfaces as "0.0000 SOL".
export const DUST_SOL_THRESHOLD = 0.001

// Charged separately from total_penalty_sol on max(0, SAM target - already activated).
function computeActivatingStakeFee(v: AuctionValidator): {
  stakeSol: number
  pmpe: number
  feeSol: number
} {
  const stakeSol = Math.max(
    0,
    finiteOr(v.auctionStake.marinadeSamTargetSol, 0) -
      finiteOr(v.marinadeActivatedStakeSol, 0),
  )
  const pmpe = finiteOr(v.revShare.activatingStakePmpe, 0)
  return { stakeSol, pmpe, feeSol: pmpeToSol(pmpe, stakeSol).toNumber() }
}

/** True once the scoring API holds the auction of `epoch`; the live run then previews the next one. */
export function isAuctionPublished(
  v: AuctionValidator,
  epoch: number,
): boolean {
  return v.auctions[0]?.epoch === epoch
}

export function expectedPenaltyKinds(
  v: AuctionValidator,
): ExpectedPenaltyKind[] {
  const penalties = computePenalties(v)
  const amounts: [ExpectedPenaltyKind, number][] = [
    ['bid_too_low', penalties.bidTooLow],
    ['blacklist', penalties.blacklist],
    ['bond_risk_fee', penalties.bondRiskFee],
    ['activating_stake_fee', computeActivatingStakeFee(v).feeSol],
  ]
  return amounts
    .filter(([, sol]) => sol > DUST_SOL_THRESHOLD)
    .map(([kind]) => kind)
}

export function diffExpectedPenalties(
  prev: ExpectedPenaltiesState | null | undefined,
  kinds: ExpectedPenaltyKind[],
  epoch: number,
  published: boolean,
): { emit: boolean; next: ExpectedPenaltiesState | null } {
  const base = prev?.epoch === epoch ? prev.kinds : []
  const union = published ? base : [...new Set([...base, ...kinds])].sort()
  return {
    emit: !published && kinds.some(kind => !base.includes(kind)),
    next: union.length > 0 ? { epoch, kinds: union } : null,
  }
}

function lamportsToSolOrNull(
  lamports: bigint | null | undefined,
): number | null {
  return lamports == null ? null : lamportsToSol(lamports).toNumber()
}

/**
 * Compute bond deficit metrics: how much more SOL is needed for 1 full epoch of bid coverage.
 * A known fundable amount caps the balance: stake below each account's floor cannot fund settlements.
 */
function computeDeficitMetrics(
  v: AuctionValidator,
  fundableSol: number | null,
): {
  epoch_cost_sol: number | null
  expected_max_eff_bid_pmpe: number | null
  deficit_sol: number | null
  required_sol: number | null
} {
  const pmpe = v.revShare.expectedMaxEffBidPmpe
  const onchainPmpe = v.revShare.onchainDistributedPmpe
  const stake = v.marinadeActivatedStakeSol
  if (!isFinite(pmpe) || !stake || !isFinite(stake)) {
    return {
      epoch_cost_sol: null,
      expected_max_eff_bid_pmpe: null,
      deficit_sol: null,
      required_sol: null,
    }
  }

  const epochCostSol = pmpeToSol(pmpe, stake).toNumber()
  const protectedStakeSol = Math.max(
    0,
    stake - finiteOr(v.unprotectedStakeSol, 0),
  )
  const onchainCostSol = isFinite(onchainPmpe)
    ? pmpeToSol(onchainPmpe, protectedStakeSol).toNumber()
    : 0

  // Required for 1 epoch of bid coverage + on-chain obligations
  const requiredSol = onchainCostSol + epochCostSol
  const bondBalance = finiteOr(v.bondBalanceSol, 0)
  const usableBalance =
    fundableSol === null ? bondBalance : Math.min(bondBalance, fundableSol)
  const deficitSol = Math.max(0, requiredSol - usableBalance)

  return {
    epoch_cost_sol: epochCostSol,
    expected_max_eff_bid_pmpe: pmpe,
    deficit_sol: deficitSol,
    required_sol: requiredSol,
  }
}

export function makeBaseEvent(
  innerType: BondsEventV1['inner_type'],
  voteAccount: string,
  bondPubkey: string,
  epoch: number,
  bondType: BondType,
  message: string,
  details: BondsEventV1['data']['details'],
): BondsEventV1 {
  return {
    type: 'bonds',
    inner_type: innerType,
    vote_account: voteAccount,
    bond_pubkey: bondPubkey,
    bond_type: bondType,
    epoch,
    data: { message, details },
    created_at: new Date().toISOString(),
  }
}

function makeEvent(
  innerType: BondsEventV1['inner_type'],
  v: AuctionValidator,
  epoch: number,
  bondType: BondType,
  configAddress: PublicKey,
  message: string,
  details: BondsEventV1['data']['details'],
): BondsEventV1 {
  return makeBaseEvent(
    innerType,
    v.voteAccount,
    bondAddress(configAddress, new PublicKey(v.voteAccount))[0].toBase58(),
    epoch,
    bondType,
    message,
    details,
  )
}

// Balance changes (lamport-level precision); shared by bidding and institutional evaluators
export function buildBondBalanceChangeEvent(
  voteAccount: string,
  bondPubkey: string,
  epoch: number,
  bondType: BondType,
  prev: ValidatorState,
  currentFundedLamports: bigint,
  currentEffectiveLamports: bigint,
): BondsEventV1 | null {
  if (currentFundedLamports === prev.funded_amount_lamports) return null
  const deltaLamports = currentFundedLamports - prev.funded_amount_lamports
  return makeBaseEvent(
    'bond_balance_change',
    voteAccount,
    bondPubkey,
    epoch,
    bondType,
    `Validator ${voteAccount} bond balance changed by ` +
      `${deltaLamports > 0n ? '+' : ''}${lamportsToSol(deltaLamports).toNumber()} SOL ` +
      `(${lamportsToSol(prev.funded_amount_lamports).toNumber()} → ${lamportsToSol(currentFundedLamports).toNumber()} SOL).`,
    {
      previous_funded_lamports: prev.funded_amount_lamports.toString(),
      current_funded_lamports: currentFundedLamports.toString(),
      delta_lamports: deltaLamports.toString(),
      previous_effective_lamports: prev.effective_amount_lamports.toString(),
      current_effective_lamports: currentEffectiveLamports.toString(),
    } satisfies BondBalanceChangeDetails,
  )
}

// Settlement detection: emit only when active, changed, and above 0.01 SOL dust
export function buildSettlementAppliedEvent(
  voteAccount: string,
  bondPubkey: string,
  epoch: number,
  bondType: BondType,
  currentSettlementLamports: bigint,
  prevSettlementLamports: bigint,
  extras: {
    bond_balance_sol: number | null
    claimable_balance_sol: number | null
    bond_good_for_n_epochs: number | null
  },
): BondsEventV1 | null {
  const MIN_SETTLEMENT_LAMPORTS = 10_000_000n
  if (
    currentSettlementLamports <= 0n ||
    currentSettlementLamports === prevSettlementLamports ||
    currentSettlementLamports < MIN_SETTLEMENT_LAMPORTS
  ) {
    return null
  }
  const totalSol = lamportsToSol(currentSettlementLamports).toNumber()
  const prevSol =
    prevSettlementLamports > 0n
      ? lamportsToSol(prevSettlementLamports).toNumber()
      : null
  return makeBaseEvent(
    'settlement_applied',
    voteAccount,
    bondPubkey,
    epoch,
    bondType,
    `Validator ${voteAccount} has a pending settlement of ` +
      `${totalSol} SOL against their bond` +
      (prevSol !== null ? ` (changed from ${prevSol} SOL).` : '.') +
      ` Claimable balance: ${extras.claimable_balance_sol} SOL.`,
    {
      settlement_total_sol: totalSol,
      previous_settlement_sol: prevSol,
      bond_balance_sol: extras.bond_balance_sol,
      claimable_balance_sol: extras.claimable_balance_sol,
      bond_good_for_n_epochs: extras.bond_good_for_n_epochs,
    } satisfies SettlementAppliedDetails,
  )
}

// Details and the last-known tail come from prev state; only the product-specific reason is passed in
export function buildValidatorDelistedEvent(
  voteAccount: string,
  bondPubkey: string,
  epoch: number,
  bondType: BondType,
  prev: ValidatorState,
  reason: string,
): BondsEventV1 {
  return makeBaseEvent(
    'validator_delisted',
    voteAccount,
    bondPubkey,
    epoch,
    bondType,
    `${reason} ` +
      `Last known balance: ${fmtSol(lamportsToSol(prev.funded_amount_lamports).toNumber())} SOL, ` +
      `last seen epoch: ${prev.epoch}.`,
    {
      last_known_funded_lamports: prev.funded_amount_lamports.toString(),
      last_known_epoch: prev.epoch,
      last_known_in_auction: prev.in_auction,
      last_known_sam_eligible: prev.sam_eligible,
    } satisfies ValidatorDelistedDetails,
  )
}

export function evaluateDeltas(
  currentValidators: AuctionValidator[],
  previousState: Map<string, ValidatorState>,
  epoch: number,
  bondType: BondType,
  logger: LoggerWrapper,
  requiredEpochs?: number | null,
  fundableByVoteAccount: ReadonlyMap<string, bigint | null> = new Map(),
): BondsEventV1[] {
  const configAddress = configAddressForBondType(bondType)
  const events: BondsEventV1[] = []
  const seenVoteAccounts = new Set<string>()

  for (const v of currentValidators) {
    seenVoteAccounts.add(v.voteAccount)
    const prev = previousState.get(v.voteAccount)
    const currentInAuction = isInAuction(v)
    const currentCap = getCapConstraint(v)
    const currentFundedLamports = solToLamports(v.bondBalanceSol)
    const currentEffectiveLamports = solToLamports(
      v.claimableBondBalanceSol ?? v.bondBalanceSol,
    )
    const fundableSol = lamportsToSolOrNull(
      fundableByVoteAccount.get(v.voteAccount),
    )
    if (!prev) {
      // First seen - new validator/bond
      const deficitMetrics = computeDeficitMetrics(v, fundableSol)
      const event = makeEvent(
        'first_seen',
        v,
        epoch,
        bondType,
        configAddress,
        `New bond detected for validator ${v.voteAccount}. ` +
          `Balance: ${v.bondBalanceSol ?? 0} SOL, ` +
          `in auction: ${currentInAuction}, ` +
          `bondGoodForNEpochs: ${!isFinite(v.bondGoodForNEpochs) ? 'N/A' : v.bondGoodForNEpochs}.`,
        {
          bond_balance_sol: v.bondBalanceSol,
          in_auction: currentInAuction,
          bond_good_for_n_epochs: roundEpochs(v.bondGoodForNEpochs),
          cap_constraint: currentCap,
          sam_eligible: v.samEligible,
          auction_stake_sol: v.auctionStake.marinadeSamTargetSol,
          marinade_activated_stake_sol: v.marinadeActivatedStakeSol,
          ...deficitMetrics,
        } satisfies FirstSeenDetails,
      )
      events.push(event)
      continue
    }

    // Auction status changes
    if (!prev.in_auction && currentInAuction) {
      events.push(
        makeEvent(
          'auction_entered',
          v,
          epoch,
          bondType,
          configAddress,
          `Validator ${v.voteAccount} entered the auction. ` +
            `Target stake: ${v.auctionStake.marinadeSamTargetSol} SOL.`,
          {
            previous_in_auction: false,
            current_in_auction: true,
            auction_stake_sol: v.auctionStake.marinadeSamTargetSol,
            bond_good_for_n_epochs: roundEpochs(v.bondGoodForNEpochs),
          } satisfies AuctionEnteredDetails,
        ),
      )
    } else if (prev.in_auction && !currentInAuction) {
      events.push(
        makeEvent(
          'auction_exited',
          v,
          epoch,
          bondType,
          configAddress,
          `Validator ${v.voteAccount} exited the auction.`,
          {
            previous_in_auction: true,
            current_in_auction: false,
            previous_auction_stake_lamports:
              prev.auction_stake_lamports.toString(),
            sam_eligible: v.samEligible,
          } satisfies AuctionExitedDetails,
        ),
      )
    }

    // Cap constraint changes
    if (prev.cap_constraint !== currentCap) {
      const currentCapSol = getCapMarinadeStakeSol(v)
      const bondBalanceSol = v.bondBalanceSol ?? null
      const prevBondBalanceSol = lamportsToSol(
        prev.funded_amount_lamports,
      ).toNumber()
      const bondBalanceDeltaSol =
        bondBalanceSol !== null ? bondBalanceSol - prevBondBalanceSol : null
      const coverageMetrics = computeDeficitMetrics(v, fundableSol)
      events.push(
        makeEvent(
          'cap_changed',
          v,
          epoch,
          bondType,
          configAddress,
          `Validator ${v.voteAccount} cap constraint changed ` +
            `from ${prev.cap_constraint ?? 'none'} to ${currentCap ?? 'none'}.`,
          {
            previous_cap: prev.cap_constraint,
            current_cap: currentCap,
            constraint_name: v.lastCapConstraint?.constraintName ?? null,
            previous_cap_type: asCapType(prev.cap_constraint),
            current_cap_type: asCapType(currentCap),
            previous_cap_sol: prev.cap_marinade_stake_sol,
            current_cap_sol: currentCapSol,
            total_left_to_cap_sol:
              v.lastCapConstraint?.totalLeftToCapSol ?? null,
            bond_balance_sol: bondBalanceSol,
            bond_balance_delta_sol: bondBalanceDeltaSol,
            required_coverage_sol: coverageMetrics.epoch_cost_sol,
          } satisfies CapChangedDetails,
        ),
      )
    }

    // Bond good for N epochs change (rounded to avoid float jitter)
    // OR deficit changed (any lamport-level difference).
    // The receiving side (notifications-bonds) applies relative-change and
    // direction filters; the producer emits all detected deltas.
    const currentEpochsRounded = roundEpochs(v.bondGoodForNEpochs)
    const deficitMetrics = computeDeficitMetrics(v, fundableSol)
    const currentDeficitSol = deficitMetrics.deficit_sol
    const currentDeficitLamports = solToLamports(currentDeficitSol)
    const previousDeficitSol = lamportsToSol(prev.deficit_lamports).toNumber()
    const epochsChanged =
      prev.bond_good_for_n_epochs !== null &&
      currentEpochsRounded !== null &&
      prev.bond_good_for_n_epochs !== currentEpochsRounded
    const epochsNewlyKnown =
      prev.bond_good_for_n_epochs === null && currentEpochsRounded !== null
    // Skip deficit comparison when current deficit is unknown (null)
    // to avoid conflating "unknown" with "zero"
    const deficitChanged =
      currentDeficitSol !== null &&
      currentDeficitLamports !== prev.deficit_lamports

    if (epochsChanged || epochsNewlyKnown || deficitChanged) {
      const message = buildUnderfundedMessage(
        v.voteAccount,
        prev.bond_good_for_n_epochs,
        currentEpochsRounded,
        previousDeficitSol,
        currentDeficitSol,
        epochsNewlyKnown,
        fundableSol !== null && deficitMetrics.required_sol !== null
          ? {
              active: finiteOr(v.bondBalanceSol, 0),
              fundable: fundableSol,
              required: deficitMetrics.required_sol,
            }
          : null,
      )
      events.push(
        makeEvent(
          'bond_underfunded_change',
          v,
          epoch,
          bondType,
          configAddress,
          message,
          {
            previous_epochs: prev.bond_good_for_n_epochs,
            current_epochs: currentEpochsRounded,
            required_epochs: requiredEpochs ?? null,
            previous_deficit_sol: previousDeficitSol,
            bond_balance_sol: v.bondBalanceSol,
            ...(fundableSol === null
              ? {}
              : { fundable_balance_sol: fundableSol }),
            marinade_activated_stake_sol: v.marinadeActivatedStakeSol,
            ...deficitMetrics,
          } satisfies BondUnderfundedChangeDetailsWithFundable,
        ),
      )
    }

    const bondPubkey = bondAddress(
      configAddress,
      new PublicKey(v.voteAccount),
    )[0].toBase58()

    const balanceEvent = buildBondBalanceChangeEvent(
      v.voteAccount,
      bondPubkey,
      epoch,
      bondType,
      prev,
      currentFundedLamports,
      currentEffectiveLamports,
    )
    if (balanceEvent) events.push(balanceEvent)

    // ds-sam exposes no settlement/withdraw split, so pending settlement stays funded - effective here
    const settlementEvent = buildSettlementAppliedEvent(
      v.voteAccount,
      bondPubkey,
      epoch,
      bondType,
      currentFundedLamports - currentEffectiveLamports,
      prev.funded_amount_lamports - prev.effective_amount_lamports,
      {
        bond_balance_sol: v.bondBalanceSol,
        claimable_balance_sol: v.claimableBondBalanceSol ?? v.bondBalanceSol,
        bond_good_for_n_epochs: roundEpochs(v.bondGoodForNEpochs),
      },
    )
    if (settlementEvent) events.push(settlementEvent)

    // Any run while this epoch's auction is unpublished, once per penalty kind per epoch.
    const penalties = computePenalties(v)
    const activating = computeActivatingStakeFee(v)
    const activatingStakeFeeDisplay =
      activating.feeSol > DUST_SOL_THRESHOLD ? activating.feeSol : 0
    if (
      diffExpectedPenalties(
        prev.expected_penalties,
        expectedPenaltyKinds(v),
        epoch,
        isAuctionPublished(v, epoch),
      ).emit
    ) {
      events.push(
        makeEvent(
          'penalty_expected',
          v,
          epoch,
          bondType,
          configAddress,
          buildPenaltyExpectedMessage(
            v.voteAccount,
            penalties,
            activatingStakeFeeDisplay,
          ),
          {
            total_penalty_sol: penalties.total,
            bid_too_low_penalty_sol: penalties.bidTooLow,
            blacklist_penalty_sol: penalties.blacklist,
            bond_risk_fee_sol: penalties.bondRiskFee,
            bid_too_low_penalty_pmpe: v.revShare.bidTooLowPenaltyPmpe,
            blacklist_penalty_pmpe: v.revShare.blacklistPenaltyPmpe,
            marinade_activated_stake_sol: v.marinadeActivatedStakeSol,
            bond_balance_sol: v.bondBalanceSol,
            bond_good_for_n_epochs: roundEpochs(v.bondGoodForNEpochs),
            activating_stake_sol: activating.stakeSol,
            activating_stake_pmpe: activating.pmpe,
            activating_stake_fee_sol: activatingStakeFeeDisplay,
          } satisfies PenaltyExpectedDetails,
        ),
      )
    }

    // SAM eligibility changes
    if (prev.sam_eligible !== v.samEligible) {
      events.push(
        makeEvent(
          'sam_eligible_change',
          v,
          epoch,
          bondType,
          configAddress,
          `Validator ${v.voteAccount} SAM eligibility changed ` +
            `from ${prev.sam_eligible} to ${v.samEligible}.`,
          {
            previous_sam_eligible: prev.sam_eligible,
            current_sam_eligible: v.samEligible,
          } satisfies SamEligibleChangeDetails,
        ),
      )
    }
  }

  // Validator was in previous SAM auction data but is no longer returned
  // (e.g., delinquent, scoring change). Does NOT mean a bond was closed on-chain.
  // Only emit for validators that actually had a funded bond or auction participation.
  for (const [voteAccount, prev] of previousState) {
    if (
      !seenVoteAccounts.has(voteAccount) &&
      (prev.funded_amount_lamports > 0n || prev.in_auction)
    ) {
      events.push(
        buildValidatorDelistedEvent(
          voteAccount,
          prev.bond_pubkey ??
            bondAddress(
              configAddress,
              new PublicKey(voteAccount),
            )[0].toBase58(),
          epoch,
          bondType,
          prev,
          `Validator ${voteAccount} is no longer present in SAM auction data.`,
        ),
      )
    }
  }

  logger.info(
    `Delta evaluation complete: ${events.length} events from ${currentValidators.length} validators (${previousState.size} previous)`,
  )

  return events
}

export function validatorToState(
  v: AuctionValidator,
  epoch: number,
  bondType: BondType,
  prev?: ValidatorState,
  fundableLamports: bigint | null = null,
): ValidatorState {
  const configAddress = configAddressForBondType(bondType)
  return {
    vote_account: v.voteAccount,
    bond_pubkey: bondAddress(
      configAddress,
      new PublicKey(v.voteAccount),
    )[0].toBase58(),
    bond_type: bondType,
    epoch,
    in_auction: isInAuction(v),
    bond_good_for_n_epochs: roundEpochs(v.bondGoodForNEpochs),
    cap_constraint: getCapConstraint(v),
    cap_marinade_stake_sol: getCapMarinadeStakeSol(v),
    funded_amount_lamports: solToLamports(v.bondBalanceSol),
    effective_amount_lamports: solToLamports(
      v.claimableBondBalanceSol ?? v.bondBalanceSol,
    ),
    auction_stake_lamports: solToLamports(v.auctionStake.marinadeSamTargetSol),
    deficit_lamports: solToLamports(
      computeDeficitMetrics(v, lamportsToSolOrNull(fundableLamports))
        .deficit_sol,
    ),
    settlement_claims_lamports: null,
    sam_eligible: v.samEligible,
    updated_at: new Date().toISOString(),
    projected_penalties: null,
    // A first-seen validator gets no penalty_expected yet, so nothing is recorded as reported.
    expected_penalties: prev
      ? diffExpectedPenalties(
          prev.expected_penalties,
          expectedPenaltyKinds(v),
          epoch,
          isAuctionPublished(v, epoch),
        ).next
      : null,
    auction_validator: toCalcValidator(v),
  }
}
