import { bs58 } from '@coral-xyz/anchor/dist/cjs/utils/bytes'
import { CliCommandError, CLIContext } from '@marinade.finance/cli-common'
import { setContext } from '@marinade.finance/ts-common'
import { VALIDATOR_BONDS_PROGRAM_ID } from '@marinade.finance/validator-bonds-sdk'
import { KeypairWallet, PubkeyWallet } from '@marinade.finance/web3js-1x'
import { Keypair } from '@solana/web3.js'
import pino from 'pino'

import { signForSubscription } from '../src/commands/manage/subscribe'

jest.mock('../src/context', () => ({
  getCliContext: () => ({ programId: VALIDATOR_BONDS_PROGRAM_ID }),
}))

const MESSAGE =
  'Subscribe bond 4ZcRRuwTaBcSgAGqXAxpJNhSWXWQqFZCM4VbYgSbPcpz to telegram at 1700000000'
const KEYPAIR = Keypair.fromSeed(new Uint8Array(32).fill(7))
const EXPECTED_SIGNATURE =
  '27VYMKfkrCJB6ChnbTqevvVc9cwq1g9zE5Gd1HLRn88JgzQB1Qsh9dYMznYuGRFuytESeekVVHXYeRFjZW47ZkLs'

beforeAll(() => {
  setContext(
    new CLIContext({
      logger: pino({ level: 'silent' }),
      commandName: 'subscribe',
    }),
  )
})

describe('signForSubscription', () => {
  it('signs with a keypair to a fixed off-chain message signature', async () => {
    const signature = await signForSubscription(
      new KeypairWallet(KEYPAIR),
      MESSAGE,
    )
    expect(signature).toBeInstanceOf(Buffer)
    expect(signature.length).toBe(64)
    expect(bs58.encode(signature)).toBe(EXPECTED_SIGNATURE)
  })

  it('refuses a wallet that cannot sign', async () => {
    await expect(
      signForSubscription(new PubkeyWallet(KEYPAIR.publicKey), MESSAGE),
    ).rejects.toThrow(CliCommandError)
  })
})
