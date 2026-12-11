import { bs58 } from '@coral-xyz/anchor/dist/cjs/utils/bytes'
import { CliCommandError, CLIContext } from '@marinade.finance/cli-common'
import { LedgerWallet, TrezorWallet } from '@marinade.finance/solana-hw-wallet'
import { setContext } from '@marinade.finance/ts-common'
import { VALIDATOR_BONDS_PROGRAM_ID } from '@marinade.finance/validator-bonds-sdk'
import { KeypairWallet, PubkeyWallet } from '@marinade.finance/web3js-1x'
import { verifySolanaSignatureBase58 } from '@marinade.finance/web3js-kit'
import { Keypair } from '@solana/web3.js'
import pino from 'pino'

import { signForSubscription } from '../src/commands/manage/subscribe'

import type { Wallet } from '@marinade.finance/web3js-1x'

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
    expect(
      await verifySolanaSignatureBase58(
        MESSAGE,
        EXPECTED_SIGNATURE,
        KEYPAIR.publicKey.toBase58(),
        VALIDATOR_BONDS_PROGRAM_ID.toBase58(),
      ),
    ).toBe(true)
  })

  it('signs with a Ledger hardware wallet', async () => {
    const ledgerSignature = new Uint8Array(64).fill(1)
    const signOffchainMessage = jest.fn().mockResolvedValue(ledgerSignature)
    const hardwareWallet = Object.assign(
      Object.create(LedgerWallet.prototype) as LedgerWallet,
      { signOffchainMessage },
    )

    const signature = await signForSubscription(
      hardwareWalletOf(hardwareWallet),
      MESSAGE,
    )

    expect(signOffchainMessage).toHaveBeenCalledTimes(1)
    expect(signOffchainMessage).toHaveBeenCalledWith(
      MESSAGE,
      VALIDATOR_BONDS_PROGRAM_ID.toBase58(),
    )
    expect(signature).toEqual(Buffer.from(ledgerSignature))
  })

  it('refuses a Trezor hardware wallet', async () => {
    const hardwareWallet = Object.create(TrezorWallet.prototype) as TrezorWallet

    await expect(
      signForSubscription(hardwareWalletOf(hardwareWallet), MESSAGE),
    ).rejects.toThrow('provide a keypair file or Ledger wallet as authority')
  })

  it('refuses a wallet that cannot sign', async () => {
    await expect(
      signForSubscription(new PubkeyWallet(KEYPAIR.publicKey), MESSAGE),
    ).rejects.toThrow(CliCommandError)
  })
})

function hardwareWalletOf(hardwareWallet: LedgerWallet | TrezorWallet): Wallet {
  return {
    publicKey: KEYPAIR.publicKey,
    signTransaction: jest.fn(),
    signAllTransactions: jest.fn(),
    hardwareWallet,
  } as Wallet
}
