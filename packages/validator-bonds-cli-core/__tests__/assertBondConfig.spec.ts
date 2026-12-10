import { CliCommandError, CLIContext } from '@marinade.finance/cli-common'
import { setContext } from '@marinade.finance/ts-common'
import {
  MARINADE_CONFIG_ADDRESS,
  MARINADE_INSTITUTIONAL_CONFIG_ADDRESS,
} from '@marinade.finance/validator-bonds-sdk'
import { Keypair } from '@solana/web3.js'
import pino from 'pino'

import { assertBondConfig } from '../src/utils'

beforeAll(() => {
  setContext(
    new CLIContext({
      logger: pino({ level: 'silent' }),
      commandName: 'test-command',
    }),
  )
})

describe('assertBondConfig', () => {
  const bondAccount = Keypair.generate().publicKey

  it('passes a bond of the expected config', () => {
    const config = Keypair.generate().publicKey
    expect(() =>
      assertBondConfig({
        bondAccount,
        bondConfig: config,
        expectedConfig: config,
      }),
    ).not.toThrow()
  })

  it('expects the Marinade config when none is given', () => {
    expect(() =>
      assertBondConfig({
        bondAccount,
        bondConfig: MARINADE_CONFIG_ADDRESS,
        expectedConfig: undefined,
      }),
    ).not.toThrow()
    expect(() =>
      assertBondConfig({
        bondAccount,
        bondConfig: Keypair.generate().publicKey,
        expectedConfig: undefined,
      }),
    ).toThrow(CliCommandError)
  })

  it('refuses a bond of another config and names the flag that accepts it', () => {
    const bondConfig = Keypair.generate().publicKey
    expect(() =>
      assertBondConfig({
        bondAccount,
        bondConfig,
        expectedConfig: MARINADE_CONFIG_ADDRESS,
      }),
    ).toThrow(`--config ${bondConfig.toBase58()}`)
  })

  it('refuses a bidding bond in the institutional CLI', () => {
    const assertBiddingBond = () =>
      assertBondConfig({
        bondAccount,
        bondConfig: MARINADE_CONFIG_ADDRESS,
        expectedConfig: MARINADE_INSTITUTIONAL_CONFIG_ADDRESS,
      })
    expect(assertBiddingBond).toThrow(CliCommandError)
    expect(assertBiddingBond).toThrow('or use the CLI of that config')
  })
})
