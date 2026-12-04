import { bondAddress } from '@marinade.finance/validator-bonds-sdk'
import { PublicKey } from '@solana/web3.js'
import pino from 'pino'

import {
  diffExpectedPenalties,
  evaluateDeltas,
  validatorToState,
  configAddressForBondType,
  solToLamports,
} from '../src/evaluate-deltas'

import type { ValidatorState } from '../src/types'
import type {
  FirstSeenDetails,
  ValidatorDelistedDetails,
  AuctionEnteredDetails,
  AuctionExitedDetails,
  CapChangedDetails,
  BondUnderfundedChangeDetails,
  BondUnderfundedChangeDetailsWithFundable,
  BondBalanceChangeDetails,
  SettlementAppliedDetails,
  PenaltyExpectedDetails,
} from '../src/types'
import type { AuctionValidator } from '@marinade.finance/ds-sam-sdk'

const logger = pino({ level: 'silent' })

// Use a deterministic valid pubkey for tests
const TEST_VOTE_ACCOUNT = '11111111111111111111111111111112'

function makeValidator(overrides: Record<string, unknown> = {}) {
  return {
    voteAccount: TEST_VOTE_ACCOUNT,
    bondBalanceSol: 10.0,
    claimableBondBalanceSol: 10.0,
    marinadeActivatedStakeSol: 50000,
    bondGoodForNEpochs: 5,
    samEligible: true,
    backstopEligible: false,
    samBlocked: false,
    lastCapConstraint: null,
    auctionStake: { marinadeSamTargetSol: 1000, externalActivatedSol: 0 },
    revShare: {
      expectedMaxEffBidPmpe: 3.2,
      onchainDistributedPmpe: 0.5,
    },
    stakePriority: 1,
    unstakePriority: 1,
    maxBondDelegation: 10000,
    bondSamStakeCapSol: 10000,
    unprotectedStakeCapSol: 0,
    unprotectedStakeSol: 0,
    bondSamHealth: 1,
    clientVersion: '2.0.0',
    voteCredits: 1000,
    aso: 'Hetzner',
    country: 'DE',
    lastBondBalanceSol: 10.0,
    totalActivatedStakeSol: 60000,
    lastMarinadeActivatedStakeSol: 50000,
    lastSamBlacklisted: false,
    inflationCommissionDec: 0.05,
    mevCommissionDec: 0.05,
    blockRewardsCommissionDec: null,
    bidCpmpe: 3.0,
    maxStakeWanted: null,
    foundationStakeSol: 0,
    selfStakeSol: 100,
    epochStats: [],
    auctions: [],
    values: {},
    bidTooLowPenalty: {},
    bondForcedUndelegation: {},
    ...overrides,
  } as unknown as AuctionValidator
}

function expectedBondPubkey(): string {
  const configAddress = configAddressForBondType('bidding')
  const [pubkey] = bondAddress(configAddress, new PublicKey(TEST_VOTE_ACCOUNT))
  return pubkey.toBase58()
}

function makePrevState(
  overrides: Partial<ValidatorState> = {},
): ValidatorState {
  return {
    vote_account: TEST_VOTE_ACCOUNT,
    bond_pubkey: expectedBondPubkey(),
    bond_type: 'bidding',
    epoch: 929,
    in_auction: true,
    bond_good_for_n_epochs: 5,
    cap_constraint: null,
    cap_marinade_stake_sol: null,
    funded_amount_lamports: 10_000_000_000n,
    effective_amount_lamports: 10_000_000_000n,
    auction_stake_lamports: 1_000_000_000_000n,
    deficit_lamports: 175_000_000_000n, // requiredSol(185) - bondBalance(10) = 175 SOL
    settlement_claims_lamports: null,
    sam_eligible: true,
    updated_at: '2025-01-01T00:00:00.000Z',
    projected_penalties: null,
    expected_penalties: null,
    ...overrides,
  }
}

describe('evaluateDeltas', () => {
  it('emits first_seen for new validator', () => {
    const validators = [makeValidator()]
    const previousState = new Map<string, ValidatorState>()

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    expect(events).toHaveLength(1)
    expect(events[0]!.inner_type).toBe('first_seen')
    expect(events[0]!.vote_account).toBe(TEST_VOTE_ACCOUNT)
    expect(events[0]!.type).toBe('bonds')
    expect(events[0]!.data.message).toContain('New bond detected')
    expect(events[0]!.bond_pubkey).toBe(expectedBondPubkey())
    expect(events[0]!.bond_type).toBe('bidding')
    expect(events[0]!.created_at).toBeDefined()
    // Deficit metrics included in first_seen
    const firstSeenDetails = events[0]!.data.details as FirstSeenDetails
    expect(firstSeenDetails.expected_max_eff_bid_pmpe).toBe(3.2)
    expect(firstSeenDetails.epoch_cost_sol).toBeCloseTo(160) // (3.2/1000)*50000
    expect(firstSeenDetails.deficit_sol).toBeDefined()
    expect(firstSeenDetails.required_sol).toBeDefined()
  })

  it('emits validator_delisted for missing funded validator', () => {
    const validators: AuctionValidator[] = []
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState())

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    expect(events).toHaveLength(1)
    expect(events[0]!.inner_type).toBe('validator_delisted')
    expect(events[0]!.vote_account).toBe(TEST_VOTE_ACCOUNT)
    expect(events[0]!.bond_pubkey).toBe(expectedBondPubkey())
    expect(events[0]!.data.message).toContain('no longer present in SAM')
    const details = events[0]!.data.details as ValidatorDelistedDetails
    expect(details.last_known_funded_lamports).toBe('10000000000')
    expect(details.last_known_epoch).toBe(929)
    expect(details.last_known_in_auction).toBe(true)
    expect(details.last_known_sam_eligible).toBe(true)
  })

  it('does not emit validator_delisted for zero-balance non-auction validator', () => {
    const validators: AuctionValidator[] = []
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({
        funded_amount_lamports: 0n,
        effective_amount_lamports: 0n,
        in_auction: false,
        auction_stake_lamports: 0n,
      }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    expect(events).toHaveLength(0)
  })

  it('emits validator_delisted for zero-balance validator that was in auction', () => {
    const validators: AuctionValidator[] = []
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({
        funded_amount_lamports: 0n,
        in_auction: true,
      }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    expect(events).toHaveLength(1)
    expect(events[0]!.inner_type).toBe('validator_delisted')
    const details = events[0]!.data.details as ValidatorDelistedDetails
    expect(details.last_known_funded_lamports).toBe('0')
    expect(details.last_known_in_auction).toBe(true)
    expect(details.last_known_sam_eligible).toBe(true)
  })

  it('emits auction_entered when validator joins auction', () => {
    const validators = [makeValidator()]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState({ in_auction: false }))

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const entered = events.find(e => e.inner_type === 'auction_entered')
    expect(entered).toBeDefined()
    const enteredDetails = entered!.data.details as AuctionEnteredDetails
    expect(enteredDetails.previous_in_auction).toBe(false)
    expect(enteredDetails.current_in_auction).toBe(true)
  })

  it('emits auction_exited when validator leaves auction', () => {
    const validators = [
      makeValidator({
        auctionStake: { marinadeSamTargetSol: 0, externalActivatedSol: 0 },
      }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState({ in_auction: true }))

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const exited = events.find(e => e.inner_type === 'auction_exited')
    expect(exited).toBeDefined()
    const exitedDetails = exited!.data.details as AuctionExitedDetails
    expect(exitedDetails.previous_in_auction).toBe(true)
    expect(exitedDetails.current_in_auction).toBe(false)
  })

  it('emits cap_changed when constraint changes', () => {
    const validators = [
      makeValidator({
        lastCapConstraint: {
          constraintType: 'BOND',
          constraintName: 'bond_cap',
        },
      }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({ cap_constraint: null }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const capChanged = events.find(e => e.inner_type === 'cap_changed')
    expect(capChanged).toBeDefined()
    const capDetails = capChanged!.data.details as CapChangedDetails
    expect(capDetails.previous_cap).toBeNull()
    expect(capDetails.current_cap).toBe('BOND')
  })

  it('emits cap_changed with numeric context and driver data', () => {
    const validators = [
      makeValidator({
        bondBalanceSol: 4.0,
        lastCapConstraint: {
          constraintType: 'BOND',
          constraintName: 'bond_cap',
          marinadeStakeSol: 5_867,
          totalLeftToCapSol: 1_000,
        },
      }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({
        cap_constraint: 'ASO',
        cap_marinade_stake_sol: 12_345,
        funded_amount_lamports: 10_000_000_000n, // 10 SOL
      }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const capChanged = events.find(e => e.inner_type === 'cap_changed')
    const d = capChanged!.data.details as CapChangedDetails
    expect(d.previous_cap_type).toBe('ASO')
    expect(d.current_cap_type).toBe('BOND')
    expect(d.previous_cap_sol).toBe(12_345)
    expect(d.current_cap_sol).toBe(5_867)
    expect(d.total_left_to_cap_sol).toBe(1_000)
    expect(d.bond_balance_sol).toBe(4.0)
    expect(d.bond_balance_delta_sol).toBe(-6.0)
    expect(d.required_coverage_sol).not.toBeNull()
  })

  it('emits bond_underfunded_change when epochs change', () => {
    const validators = [makeValidator({ bondGoodForNEpochs: 2 })]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({ bond_good_for_n_epochs: 5 }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const underfunded = events.find(
      e => e.inner_type === 'bond_underfunded_change',
    )
    expect(underfunded).toBeDefined()
    const underfundedDetails = underfunded!.data
      .details as BondUnderfundedChangeDetails
    expect(underfundedDetails.previous_epochs).toBe(5)
    expect(underfundedDetails.current_epochs).toBe(2)
    // Deficit metrics derived from revShare
    expect(underfundedDetails.expected_max_eff_bid_pmpe).toBe(3.2)
    expect(underfundedDetails.epoch_cost_sol).toBeCloseTo((3.2 / 1000) * 50000) // 160 SOL
    expect(underfundedDetails.deficit_sol).toBeGreaterThan(0)
    expect(underfundedDetails.required_sol).toBeGreaterThan(0)
    // previous_deficit_sol carries the prior state's deficit so the consumer
    // can compute Δ for direction + min-change-pct gating.
    expect(underfundedDetails.previous_deficit_sol).toBeCloseTo(175)
    // Combined message must include both metrics with arrow + delta.
    expect(underfunded!.data.message).toMatch(/coverage 5 → 2 epochs \(Δ -3\)/)
    expect(underfunded!.data.message).toMatch(/top-up needed .* SOL \(Δ /)
  })

  it('carries required_epochs so the offset can be undone', () => {
    const validators = [makeValidator({ bondGoodForNEpochs: -3.12 })]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({ bond_good_for_n_epochs: 5 }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
      5,
    )

    const underfunded = events.find(
      e => e.inner_type === 'bond_underfunded_change',
    )
    const details = underfunded!.data.details as BondUnderfundedChangeDetails
    expect(details.required_epochs).toBe(5)
    expect(details.current_epochs).toBe(-3.12)
  })

  it('emits required_epochs null when the caller does not supply it', () => {
    const validators = [makeValidator({ bondGoodForNEpochs: 2 })]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({ bond_good_for_n_epochs: 5 }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const underfunded = events.find(
      e => e.inner_type === 'bond_underfunded_change',
    )
    const details = underfunded!.data.details as BondUnderfundedChangeDetails
    expect(details.required_epochs).toBeNull()
  })

  it('emits bond_balance_change when funded amount changes', () => {
    // Previous: 10 SOL, Current: 8 SOL
    const validators = [makeValidator({ bondBalanceSol: 8.0 })]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({ funded_amount_lamports: 10_000_000_000n }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const balanceChange = events.find(
      e => e.inner_type === 'bond_balance_change',
    )
    expect(balanceChange).toBeDefined()
    const balanceDetails = balanceChange!.data
      .details as BondBalanceChangeDetails
    expect(balanceDetails.delta_lamports).toBe('-2000000000')
  })

  it('suppresses bond_underfunded_change on float jitter', () => {
    // Previous: 5.00, Current: 4.999999999 — rounds to 5.00, no event
    const validators = [makeValidator({ bondGoodForNEpochs: 4.999999999 })]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({ bond_good_for_n_epochs: 5.0 }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const underfunded = events.find(
      e => e.inner_type === 'bond_underfunded_change',
    )
    expect(underfunded).toBeUndefined()
  })

  it('emits bond_underfunded_change on meaningful epoch change', () => {
    // Previous: 5.00, Current: 4.98 — rounds to 4.98, different from 5.00
    const validators = [makeValidator({ bondGoodForNEpochs: 4.98 })]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({ bond_good_for_n_epochs: 5.0 }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const underfunded = events.find(
      e => e.inner_type === 'bond_underfunded_change',
    )
    expect(underfunded).toBeDefined()
  })

  it('emits bond_underfunded_change on deficit change even when rounded epochs are unchanged', () => {
    // Same rounded epochs (5.00) but different deficit due to different bond balance
    // Previous: bondBalanceSol=10 -> deficit=175, Current: bondBalanceSol=5 -> deficit=180
    const validators = [makeValidator({ bondBalanceSol: 5.0 })]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({
        bond_good_for_n_epochs: 5.0,
        funded_amount_lamports: 10_000_000_000n,
        deficit_lamports: 175_000_000_000n,
      }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const underfunded = events.find(
      e => e.inner_type === 'bond_underfunded_change',
    )
    expect(underfunded).toBeDefined()
    const deficitDetails = underfunded!.data
      .details as BondUnderfundedChangeDetails
    expect(deficitDetails.deficit_sol).toBeGreaterThan(175)
    // Even when rounded epochs match, previous_deficit_sol is populated so
    // the consumer can compare against current_deficit.
    expect(deficitDetails.previous_deficit_sol).toBeCloseTo(175)
  })

  it('emits no events when nothing changed', () => {
    const validators = [makeValidator()]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState())

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    expect(events).toHaveLength(0)
  })

  // --- settlement_applied ---

  it('emits settlement_applied when new settlement appears', () => {
    // bondBalanceSol=10, claimableBondBalanceSol=8 => 2 SOL settlement
    const validators = [
      makeValidator({ bondBalanceSol: 10.0, claimableBondBalanceSol: 8.0 }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState())

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const settlement = events.find(e => e.inner_type === 'settlement_applied')
    expect(settlement).toBeDefined()
    const details = settlement!.data.details as SettlementAppliedDetails
    expect(details.settlement_total_sol).toBe(2)
    expect(details.previous_settlement_sol).toBeNull()
    expect(details.bond_balance_sol).toBe(10)
    expect(details.claimable_balance_sol).toBe(8)
  })

  it('suppresses settlement_applied below dust threshold', () => {
    // 0.005 SOL settlement < MIN_SETTLEMENT_LAMPORTS (0.01 SOL)
    const validators = [
      makeValidator({ bondBalanceSol: 10.0, claimableBondBalanceSol: 9.995 }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState())

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const settlement = events.find(e => e.inner_type === 'settlement_applied')
    expect(settlement).toBeUndefined()
  })

  it('suppresses settlement_applied when unchanged', () => {
    // Both prev and current have same 2 SOL settlement
    const validators = [
      makeValidator({ bondBalanceSol: 10.0, claimableBondBalanceSol: 8.0 }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({
        funded_amount_lamports: 10_000_000_000n,
        effective_amount_lamports: 8_000_000_000n,
      }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const settlement = events.find(e => e.inner_type === 'settlement_applied')
    expect(settlement).toBeUndefined()
  })

  it('includes previous_settlement_sol when settlement changes', () => {
    // Prev had 1 SOL settlement, now 3 SOL
    const validators = [
      makeValidator({ bondBalanceSol: 10.0, claimableBondBalanceSol: 7.0 }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({
        funded_amount_lamports: 10_000_000_000n,
        effective_amount_lamports: 9_000_000_000n,
      }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const settlement = events.find(e => e.inner_type === 'settlement_applied')
    expect(settlement).toBeDefined()
    const details = settlement!.data.details as SettlementAppliedDetails
    expect(details.settlement_total_sol).toBe(3)
    expect(details.previous_settlement_sol).toBe(1)
  })

  // --- penalty_expected ---

  it('emits penalty_expected on epoch change with bid_too_low penalty', () => {
    // bidTooLowPenaltyPmpe=0.5, stake=50000 => penalty = 0.5/1000*50000 = 25 SOL
    const validators = [
      makeValidator({
        revShare: {
          expectedMaxEffBidPmpe: 3.2,
          onchainDistributedPmpe: 0.5,
          bidTooLowPenaltyPmpe: 0.5,
          blacklistPenaltyPmpe: 0,
        },
        values: { bondRiskFeeSol: 0 },
      }),
    ]
    const previousState = new Map<string, ValidatorState>()
    // prev.epoch=929, current epoch=930 => epoch changed
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState())

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const penalty = events.find(e => e.inner_type === 'penalty_expected')
    expect(penalty).toBeDefined()
    const details = penalty!.data.details as PenaltyExpectedDetails
    expect(details.bid_too_low_penalty_sol).toBe(25)
    expect(details.blacklist_penalty_sol).toBe(0)
    expect(details.bond_risk_fee_sol).toBe(0)
    expect(details.total_penalty_sol).toBe(25)
    expect(details.bid_too_low_penalty_pmpe).toBe(0.5)
    expect(details.marinade_activated_stake_sol).toBe(50000)
  })

  describe('penalty_expected gate', () => {
    function penalized(overrides: Record<string, unknown> = {}) {
      return makeValidator({
        revShare: {
          expectedMaxEffBidPmpe: 3.2,
          onchainDistributedPmpe: 0.5,
          bidTooLowPenaltyPmpe: 0.5,
          blacklistPenaltyPmpe: 0,
        },
        values: { bondRiskFeeSol: 0 },
        auctions: [{ epoch: 929, bidPmpe: 1, effParticipatingBidPmpe: 1 }],
        ...overrides,
      })
    }

    function expectedEvents(
      v: AuctionValidator,
      prev: Partial<ValidatorState>,
    ) {
      const previousState = new Map<string, ValidatorState>()
      previousState.set(TEST_VOTE_ACCOUNT, makePrevState(prev))
      return evaluateDeltas([v], previousState, 930, 'bidding', logger).filter(
        e => e.inner_type === 'penalty_expected',
      )
    }

    it('emits on a later run of the same epoch while the auction is unpublished', () => {
      expect(expectedEvents(penalized(), { epoch: 930 })).toHaveLength(1)
    })

    it('does not repeat a kind already reported this epoch', () => {
      const events = expectedEvents(penalized(), {
        epoch: 930,
        expected_penalties: { epoch: 930, kinds: ['bid_too_low'] },
      })
      expect(events).toHaveLength(0)
    })

    it('stays silent once the auction of the epoch is published', () => {
      const v = penalized({
        auctions: [{ epoch: 930, bidPmpe: 1, effParticipatingBidPmpe: 1 }],
      })
      expect(expectedEvents(v, { epoch: 930 })).toHaveLength(0)
    })

    it('a new kind in the same epoch emits one event with every amount', () => {
      const v = penalized({ values: { bondRiskFeeSol: 2 } })
      const events = expectedEvents(v, {
        epoch: 930,
        expected_penalties: { epoch: 930, kinds: ['bid_too_low'] },
      })
      expect(events).toHaveLength(1)
      const details = events[0]!.data.details as PenaltyExpectedDetails
      expect(details.bid_too_low_penalty_sol).toBe(25)
      expect(details.bond_risk_fee_sol).toBe(2)
    })

    it('a kind that disappears emits nothing', () => {
      const v = penalized({
        revShare: {
          expectedMaxEffBidPmpe: 3.2,
          onchainDistributedPmpe: 0.5,
          bidTooLowPenaltyPmpe: 0,
          blacklistPenaltyPmpe: 0,
        },
        values: { bondRiskFeeSol: 2 },
      })
      const events = expectedEvents(v, {
        epoch: 930,
        expected_penalties: {
          epoch: 930,
          kinds: ['bid_too_low', 'bond_risk_fee'],
        },
      })
      expect(events).toHaveLength(0)
    })

    it('kinds reported in the previous epoch do not block a new epoch', () => {
      const events = expectedEvents(penalized(), {
        epoch: 929,
        expected_penalties: { epoch: 929, kinds: ['bid_too_low'] },
      })
      expect(events).toHaveLength(1)
    })

    it('no auction history counts as unpublished', () => {
      expect(
        expectedEvents(penalized({ auctions: [] }), { epoch: 930 }),
      ).toHaveLength(1)
    })

    it('an activating-stake fee alone emits once', () => {
      const v = penalized({
        revShare: {
          expectedMaxEffBidPmpe: 3.2,
          onchainDistributedPmpe: 0.5,
          bidTooLowPenaltyPmpe: 0,
          blacklistPenaltyPmpe: 0,
          activatingStakePmpe: 1,
        },
        auctionStake: { marinadeSamTargetSol: 60000, externalActivatedSol: 0 },
      })
      expect(expectedEvents(v, { epoch: 930 })).toHaveLength(1)
      expect(
        expectedEvents(v, {
          epoch: 930,
          expected_penalties: { epoch: 930, kinds: ['activating_stake_fee'] },
        }),
      ).toHaveLength(0)
    })
  })

  describe('diffExpectedPenalties', () => {
    it('unpublished, new kind -> emit and union', () => {
      expect(
        diffExpectedPenalties(
          { epoch: 930, kinds: ['bond_risk_fee'] },
          ['bid_too_low'],
          930,
          false,
        ),
      ).toEqual({
        emit: true,
        next: { epoch: 930, kinds: ['bid_too_low', 'bond_risk_fee'] },
      })
    })

    it('unpublished, known kind -> no emit, set kept', () => {
      expect(
        diffExpectedPenalties(
          { epoch: 930, kinds: ['bid_too_low'] },
          ['bid_too_low'],
          930,
          false,
        ),
      ).toEqual({ emit: false, next: { epoch: 930, kinds: ['bid_too_low'] } })
    })

    it('published -> no emit, same-epoch set carried', () => {
      expect(
        diffExpectedPenalties(
          { epoch: 930, kinds: ['blacklist'] },
          ['bid_too_low'],
          930,
          true,
        ),
      ).toEqual({ emit: false, next: { epoch: 930, kinds: ['blacklist'] } })
    })

    it('older epoch set is dropped', () => {
      expect(
        diffExpectedPenalties(
          { epoch: 929, kinds: ['blacklist'] },
          [],
          930,
          false,
        ),
      ).toEqual({ emit: false, next: null })
    })

    it('null previous and no kinds -> null', () => {
      expect(diffExpectedPenalties(null, [], 930, false)).toEqual({
        emit: false,
        next: null,
      })
    })
  })

  it('suppresses penalty_expected below threshold', () => {
    // bidTooLowPenaltyPmpe tiny => total <= 0.001 SOL
    const validators = [
      makeValidator({
        revShare: {
          expectedMaxEffBidPmpe: 3.2,
          onchainDistributedPmpe: 0.5,
          bidTooLowPenaltyPmpe: 0.00001,
          blacklistPenaltyPmpe: 0,
        },
        values: { bondRiskFeeSol: 0 },
      }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState())

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const penalty = events.find(e => e.inner_type === 'penalty_expected')
    expect(penalty).toBeUndefined()
  })

  it('emits penalty_expected with blacklist penalty', () => {
    const validators = [
      makeValidator({
        revShare: {
          expectedMaxEffBidPmpe: 3.2,
          onchainDistributedPmpe: 0.5,
          bidTooLowPenaltyPmpe: 0,
          blacklistPenaltyPmpe: 1.0,
        },
        values: { bondRiskFeeSol: 0 },
      }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState())

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const penalty = events.find(e => e.inner_type === 'penalty_expected')
    expect(penalty).toBeDefined()
    const details = penalty!.data.details as PenaltyExpectedDetails
    // blacklist = 1.0/1000 * 50000 = 50 SOL
    expect(details.blacklist_penalty_sol).toBe(50)
    expect(details.bid_too_low_penalty_sol).toBe(0)
    expect(details.total_penalty_sol).toBe(50)
  })

  it('emits penalty_expected with bond_risk_fee', () => {
    const validators = [
      makeValidator({
        revShare: {
          expectedMaxEffBidPmpe: 3.2,
          onchainDistributedPmpe: 0.5,
          bidTooLowPenaltyPmpe: 0,
          blacklistPenaltyPmpe: 0,
        },
        values: { bondRiskFeeSol: 5.5 },
      }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState())

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const penalty = events.find(e => e.inner_type === 'penalty_expected')
    expect(penalty).toBeDefined()
    const details = penalty!.data.details as PenaltyExpectedDetails
    expect(details.bond_risk_fee_sol).toBe(5.5)
    expect(details.bid_too_low_penalty_sol).toBe(0)
    expect(details.blacklist_penalty_sol).toBe(0)
    expect(details.total_penalty_sol).toBe(5.5)
  })

  it('emits penalty_expected with activating-stake fee fields', () => {
    // activating_stake_sol = max(0, SAM target 60000 - already activated 50000) = 10000
    // activating_stake_fee_sol = 10000 * 2.0 / 1000 = 20
    // total_penalty_sol must NOT include the activating-stake fee (it is a separate line item).
    const validators = [
      makeValidator({
        marinadeActivatedStakeSol: 50000,
        auctionStake: {
          marinadeSamTargetSol: 60000,
          externalActivatedSol: 0,
        },
        revShare: {
          expectedMaxEffBidPmpe: 3.2,
          onchainDistributedPmpe: 0.5,
          bidTooLowPenaltyPmpe: 0.5,
          blacklistPenaltyPmpe: 0,
          activatingStakePmpe: 2.0,
        },
        values: { bondRiskFeeSol: 0 },
      }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState())

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const penalty = events.find(e => e.inner_type === 'penalty_expected')
    expect(penalty).toBeDefined()
    const details = penalty!.data.details as PenaltyExpectedDetails
    expect(details.activating_stake_sol).toBe(10000)
    expect(details.activating_stake_pmpe).toBe(2.0)
    expect(details.activating_stake_fee_sol).toBe(20)
    // bid_too_low only: 0.5/1000 * 50000 = 25 SOL; activating-stake fee (20) is NOT rolled in.
    expect(details.total_penalty_sol).toBe(25)
  })

  it('emits penalty_expected when only activating-stake fee is present (no bond-side penalty)', () => {
    // penalties.total = 0 (no bidTooLow, no blacklist, no bondRiskFee)
    // activating_stake_sol = max(0, 60000 - 50000) = 10000; pmpe 3.0 => activating-stake fee = 30 SOL
    const validators = [
      makeValidator({
        marinadeActivatedStakeSol: 50000,
        auctionStake: {
          marinadeSamTargetSol: 60000,
          externalActivatedSol: 0,
        },
        revShare: {
          expectedMaxEffBidPmpe: 3.2,
          onchainDistributedPmpe: 0.5,
          bidTooLowPenaltyPmpe: 0,
          blacklistPenaltyPmpe: 0,
          activatingStakePmpe: 3.0,
        },
        values: { bondRiskFeeSol: 0 },
      }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState())

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const penalty = events.find(e => e.inner_type === 'penalty_expected')
    expect(penalty).toBeDefined()
    const details = penalty!.data.details as PenaltyExpectedDetails
    expect(details.total_penalty_sol).toBe(0)
    expect(details.activating_stake_fee_sol).toBe(30)
    // Emitter message uses the "activating-stake fee" wording and the
    // pure-fee template (no bond-side charges)
    expect(penalty!.data.message).toContain(
      'activating-stake fee of 30.0000 SOL',
    )
    expect(penalty!.data.message).toContain('separate from bond penalties')
  })

  it('zeroes sub-dust activating-stake fee while bond-side penalty triggers emit', () => {
    // bid_too_low (25 SOL) triggers the emit; activating-stake fee is sub-dust
    // (0.0008 SOL < 0.001) and must NOT surface in the message or details.
    // activating_stake_sol = max(0, 60000 - 50000) = 10000;
    // pmpe 0.00008 => fee = 10000 * 0.00008 / 1000 = 0.0008 SOL.
    const validators = [
      makeValidator({
        marinadeActivatedStakeSol: 50000,
        auctionStake: {
          marinadeSamTargetSol: 60000,
          externalActivatedSol: 0,
        },
        revShare: {
          expectedMaxEffBidPmpe: 3.2,
          onchainDistributedPmpe: 0.5,
          bidTooLowPenaltyPmpe: 0.5,
          blacklistPenaltyPmpe: 0,
          activatingStakePmpe: 0.00008,
        },
        values: { bondRiskFeeSol: 0 },
      }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState())

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const penalty = events.find(e => e.inner_type === 'penalty_expected')
    expect(penalty).toBeDefined()
    const details = penalty!.data.details as PenaltyExpectedDetails
    // Inputs are preserved (they are not the fee).
    expect(details.activating_stake_sol).toBe(10000)
    expect(details.activating_stake_pmpe).toBe(0.00008)
    // Sub-dust fee is zeroed for display.
    expect(details.activating_stake_fee_sol).toBe(0)
    // Message must not mention the activating-stake fee.
    expect(penalty!.data.message).not.toContain('activating-stake fee')
  })

  it('emits penalty_expected with zero activating-stake fields when SAM target <= activated', () => {
    const validators = [
      makeValidator({
        marinadeActivatedStakeSol: 50000,
        auctionStake: {
          marinadeSamTargetSol: 40000,
          externalActivatedSol: 0,
        },
        revShare: {
          expectedMaxEffBidPmpe: 3.2,
          onchainDistributedPmpe: 0.5,
          bidTooLowPenaltyPmpe: 0.5,
          blacklistPenaltyPmpe: 0,
          activatingStakePmpe: 2.0,
        },
        values: { bondRiskFeeSol: 0 },
      }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState())

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const details = events.find(e => e.inner_type === 'penalty_expected')!.data
      .details as PenaltyExpectedDetails
    expect(details.activating_stake_sol).toBe(0)
    expect(details.activating_stake_fee_sol).toBe(0)
  })

  it('emits multiple events for multiple changes on same validator', () => {
    // Bond balance dropped AND cap constraint changed AND exited auction
    const validators = [
      makeValidator({
        bondBalanceSol: 1.0,
        claimableBondBalanceSol: 1.0,
        auctionStake: { marinadeSamTargetSol: 0, externalActivatedSol: 0 },
        lastCapConstraint: {
          constraintType: 'BOND',
          constraintName: 'bond_cap',
        },
        bondGoodForNEpochs: 0.5,
      }),
    ]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(TEST_VOTE_ACCOUNT, makePrevState())

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const types = events.map(e => e.inner_type)
    expect(types).toContain('auction_exited')
    expect(types).toContain('cap_changed')
    expect(types).toContain('bond_underfunded_change')
    expect(types).toContain('bond_balance_change')
    expect(events.length).toBeGreaterThanOrEqual(4)
  })

  it('detects 1 lamport change', () => {
    // 10 SOL + 1 lamport = 10.000000001
    const validators = [makeValidator({ bondBalanceSol: 10.000000001 })]
    const previousState = new Map<string, ValidatorState>()
    previousState.set(
      TEST_VOTE_ACCOUNT,
      makePrevState({ funded_amount_lamports: 10_000_000_000n }),
    )

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    const balanceChange = events.find(
      e => e.inner_type === 'bond_balance_change',
    )
    expect(balanceChange).toBeDefined()
    const lamportDetails = balanceChange!.data
      .details as BondBalanceChangeDetails
    expect(lamportDetails.delta_lamports).toBe('1')
  })

  it('produces finite numbers when SDK aggregate fields are NaN', () => {
    // The DS SAM SDK initializes several aggregate fields to `NaN` in
    // `validatorAggDefaults()` and only fills them in for eligible
    // validators. `value ?? 0` does NOT catch NaN, so any NaN that leaked
    // into the event payload made slonik's `sql.jsonb` throw
    // `JSON payload cannot be stringified.` (safe-stable-stringify strict).
    // This test reproduces those NaN inputs and asserts every numeric leaf
    // in every emitted event is finite.
    const validators = [
      makeValidator({
        // SDK ineligibleValidatorAggDefaults() leaves these as NaN
        unprotectedStakeSol: NaN,
        bondGoodForNEpochs: NaN,
        unprotectedStakeCapSol: NaN,
        bondSamStakeCapSol: NaN,
        // Conditional auction-side fields can also stay NaN/undefined
        values: { bondRiskFeeSol: NaN },
        revShare: {
          expectedMaxEffBidPmpe: 3.2,
          onchainDistributedPmpe: 0.5,
          // Triggers a penalty_expected emit so the path is exercised
          bidTooLowPenaltyPmpe: 0.5,
          // omitted: blacklistPenaltyPmpe, activatingStakePmpe → undefined
        },
      }),
    ]
    const previousState = new Map<string, ValidatorState>()

    const events = evaluateDeltas(
      validators,
      previousState,
      930,
      'bidding',
      logger,
    )

    expect(events.length).toBeGreaterThan(0)

    function collectNonFinite(
      value: unknown,
      path: string,
      out: string[],
    ): void {
      if (typeof value === 'number') {
        if (!isFinite(value)) out.push(`${path}=${value}`)
      } else if (Array.isArray(value)) {
        value.forEach((v, i) => collectNonFinite(v, `${path}[${i}]`, out))
      } else if (value !== null && typeof value === 'object') {
        for (const [k, v] of Object.entries(value)) {
          collectNonFinite(v, `${path}.${k}`, out)
        }
      }
    }

    const offenders: string[] = []
    for (const event of events) {
      collectNonFinite(event, event.inner_type, offenders)
    }
    expect(offenders).toEqual([])
  })
})

describe('validatorToState', () => {
  it('converts AuctionValidator to ValidatorState', () => {
    const v = makeValidator()
    const state = validatorToState(v, 930, 'bidding')

    expect(state.vote_account).toBe(TEST_VOTE_ACCOUNT)
    expect(state.bond_pubkey).toBe(expectedBondPubkey())
    expect(state.bond_type).toBe('bidding')
    expect(state.epoch).toBe(930)
    expect(state.in_auction).toBe(true)
    expect(state.bond_good_for_n_epochs).toBe(5) // rounded via roundEpochs
    expect(state.cap_constraint).toBeNull()
    expect(state.funded_amount_lamports).toBe(10_000_000_000n)
    expect(state.deficit_lamports).toBe(175_000_000_000n) // requiredSol(185) - bondBalance(10) = 175
    expect(state.settlement_claims_lamports).toBeNull()
    expect(state.sam_eligible).toBe(true)
    expect(state.auction_validator).toBeDefined()
    expect(
      (state.auction_validator as Record<string, unknown>).voteAccount,
    ).toBe(TEST_VOTE_ACCOUNT)
    expect(state.expected_penalties).toBeNull()
  })

  it('records the kinds reported this epoch, carried once the auction is published', () => {
    const penalized = (auctionEpoch: number) =>
      makeValidator({
        revShare: { bidTooLowPenaltyPmpe: 0.5, blacklistPenaltyPmpe: 0 },
        values: { bondRiskFeeSol: 0 },
        auctions: [{ epoch: auctionEpoch }],
      })
    expect(
      validatorToState(penalized(929), 930, 'bidding').expected_penalties,
    ).toBeNull()
    expect(
      validatorToState(penalized(929), 930, 'bidding', makePrevState())
        .expected_penalties,
    ).toEqual({ epoch: 930, kinds: ['bid_too_low'] })
    expect(
      validatorToState(
        penalized(930),
        930,
        'bidding',
        makePrevState({
          expected_penalties: { epoch: 930, kinds: ['blacklist'] },
        }),
      ).expected_penalties,
    ).toEqual({ epoch: 930, kinds: ['blacklist'] })
  })
})

describe('solToLamports', () => {
  it('converts whole and fractional SOL exactly', () => {
    expect(solToLamports(0)).toBe(0n)
    expect(solToLamports(1)).toBe(1_000_000_000n)
    expect(solToLamports(1.5)).toBe(1_500_000_000n)
    expect(solToLamports(0.000000001)).toBe(1n)
    expect(solToLamports(123.456789123)).toBe(123_456_789_123n)
  })

  it('handles negative amounts', () => {
    expect(solToLamports(-1.25)).toBe(-1_250_000_000n)
  })

  it('truncates sub-lamport fractions at lamport precision', () => {
    expect(solToLamports(0.0000000014)).toBe(1n)
    expect(solToLamports(0.0000000016)).toBe(1n)
    expect(solToLamports(-0.0000000016)).toBe(-1n)
  })

  it('returns 0 for null/undefined/non-finite', () => {
    expect(solToLamports(null)).toBe(0n)
    expect(solToLamports(undefined)).toBe(0n)
    expect(solToLamports(Number.NaN)).toBe(0n)
    expect(solToLamports(Number.POSITIVE_INFINITY)).toBe(0n)
  })

  it('matches printed decimal for values where float multiply drifts', () => {
    // 8.316: 8.316 * 1e9 = 8316000000.000002 — Math.round is fine here, but
    // the string path must agree with the double's printed representation.
    expect(solToLamports(8.316)).toBe(8_316_000_000n)
    expect(solToLamports(35.891)).toBe(35_891_000_000n)
  })
})

describe('evaluateDeltas with fundable amount', () => {
  const SOL = 1_000_000_000n

  function underfunded(
    v: AuctionValidator,
    fundable: Map<string, bigint | null>,
  ) {
    return evaluateDeltas(
      [v],
      new Map([[TEST_VOTE_ACCOUNT, makePrevState()]]),
      930,
      'bidding',
      logger,
      null,
      fundable,
    ).filter(e => e.inner_type === 'bond_underfunded_change')
  }

  function details(v: AuctionValidator, fundable: bigint | null) {
    const [event] = underfunded(v, new Map([[TEST_VOTE_ACCOUNT, fundable]]))
    return {
      message: event!.data.message,
      details: event!.data.details as BondUnderfundedChangeDetailsWithFundable,
    }
  }

  it('an empty map emits no fundable key and the plain message', () => {
    const [event] = underfunded(
      makeValidator({ bondBalanceSol: 200 }),
      new Map(),
    )
    expect('fundable_balance_sol' in event!.data.details).toBe(false)
    expect(event!.data.message).not.toContain('fundable')
  })

  it('a null fundable behaves like an unknown one', () => {
    const { details: d, message } = details(
      makeValidator({ bondBalanceSol: 200 }),
      null,
    )
    expect(d.deficit_sol).toBe(0)
    expect('fundable_balance_sol' in d).toBe(false)
    expect(message).not.toContain('fundable')
  })

  it('fundable at or above required keeps the deficit at zero', () => {
    const { details: d, message } = details(
      makeValidator({ bondBalanceSol: 200 }),
      190n * SOL,
    )
    expect(d.deficit_sol).toBe(0)
    expect(d.fundable_balance_sol).toBe(190)
    expect(message).toContain(
      'Active balance 200 SOL, fundable balance 190 SOL, required 185 SOL.',
    )
  })

  it('only fundable short -> deficit from fundable, zero fundable is emitted', () => {
    const { details: d } = details(makeValidator({ bondBalanceSol: 200 }), 0n)
    expect(d.deficit_sol).toBe(185)
    expect(d.bond_balance_sol).toBe(200)
    expect(d.fundable_balance_sol).toBe(0)
  })

  it('fundable below a short balance -> deficit from fundable', () => {
    const { details: d } = details(makeValidator(), 4n * SOL)
    expect(d.deficit_sol).toBe(181)
  })

  it('fundable above a short balance -> deficit from the balance, unchanged', () => {
    const v = makeValidator()
    expect(
      underfunded(v, new Map([[TEST_VOTE_ACCOUNT, 50n * SOL]])),
    ).toHaveLength(0)
    expect(
      validatorToState(v, 930, 'bidding', undefined, 50n * SOL)
        .deficit_lamports,
    ).toBe(175n * SOL)
  })

  it('first_seen folds fundable into the deficit and carries no fundable key', () => {
    const [event] = evaluateDeltas(
      [makeValidator({ bondBalanceSol: 200 })],
      new Map(),
      930,
      'bidding',
      logger,
      null,
      new Map([[TEST_VOTE_ACCOUNT, 0n]]),
    )
    expect(event!.inner_type).toBe('first_seen')
    const d = event!.data.details as FirstSeenDetails
    expect(d.deficit_sol).toBe(185)
    expect('fundable_balance_sol' in d).toBe(false)
  })

  it('validatorToState persists the folded deficit', () => {
    const v = makeValidator({ bondBalanceSol: 200 })
    expect(validatorToState(v, 930, 'bidding').deficit_lamports).toBe(0n)
    expect(
      validatorToState(v, 930, 'bidding', undefined, 0n).deficit_lamports,
    ).toBe(185n * SOL)
  })
})
