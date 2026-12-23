// Manually pre-defined compute units cap. Used to be defined on CLI execution.
// Manual definition puts the cap a over-funded (~twice what was taken in tests).
// Its not automatically calculated but easy to be implemented.
// ---
// Purpose:
// Having the defined limit of compute units make possible to tip the priority fee with bigger amount and pay less.
// https://www.helius.dev/blog/priority-fees-understanding-solanas-transaction-fee-mechanics

import { createOption } from 'commander'

import type { Option } from 'commander'

export const CANCEL_WITHDRAW_REQUEST_LIMIT_UNITS = 27_000
// this is the limit for the claim withdraw request + merge as it is within the same CLI command
export const CLAIM_WITHDRAW_REQUEST_LIMIT_UNITS = 600_000
export const CONFIGURE_BOND_LIMIT_UNITS = 24_000
export const CONFIGURE_BOND_MINT_LIMIT_UNITS = 60_000
export const CONFIGURE_CONFIG_LIMIT_UNITS = 21_000
export const EMERGENCY_LIMIT_UNITS = 19_000
export const FUND_BOND_LIMIT_UNITS = 100_000
export const FUND_BOND_WITH_SOL_LIMIT_UNITS = 200_000
export const FUND_BOND_SELF_OWNED_LIMIT_UNITS = 80_000
export const REFUND_BOND_BALANCE_LIMIT_UNITS = 50_000
export const INIT_BOND_LIMIT_UNITS = 50_000
export const INIT_CONFIG_LIMIT_UNITS = 45_000
export const INIT_WITHDRAW_REQUEST_LIMIT_UNITS = 57_000
export const MERGE_STAKE_LIMIT_UNITS = 100_000
export const MINT_BOND_LIMIT_UNITS = 200_000
export const CLOSE_SETTLEMENT_LIMIT_UNITS = 50_000
export const RESET_STAKE_LIMIT_UNITS = 50_000
export const INIT_BOND_CONFIG_COMMISSION_LIMIT_UNITS = 50_000
export const CONFIGURE_BOND_CONFIG_COMMISSION_LIMIT_UNITS = 24_000

export function computeUnitLimitOption(defaultValue: number): Option {
  return createOption(
    '--compute-unit-limit <number>',
    'Compute unit limit for the transaction',
  )
    .default(defaultValue)
    .argParser(v => parseInt(v, 10))
}
