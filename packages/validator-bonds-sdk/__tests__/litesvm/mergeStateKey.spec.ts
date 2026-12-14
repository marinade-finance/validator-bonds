import { U64_MAX } from '@marinade.finance/web3js-1x'
import { Keypair } from '@solana/web3.js'
import BN from 'bn.js'

import { mergeStateKey } from '../../src/orchestrators/orchestrateWithdrawRequest'

import type { StakeAccountParsed } from '../../src'
import type { StakeHistoryEntry } from '@anza-xyz/solana-rpc-get-stake-activation'
import type { ProgramAccountInfo } from '@marinade.finance/web3js-1x'

const EPOCH = 12n
const SOL = new BN(1_000_000_000)

function stakeAccount(
  activationEpoch: number | null,
  deactivationEpoch: BN | null,
): ProgramAccountInfo<StakeAccountParsed> {
  const delegated = activationEpoch !== null
  return {
    publicKey: Keypair.generate().publicKey,
    account: {
      lamports: SOL.muln(100).toNumber(),
      data: {
        voter: delegated ? Keypair.generate().publicKey : null,
        stakedLamports: delegated ? SOL.muln(100) : null,
        activationEpoch: delegated ? new BN(activationEpoch) : null,
        deactivationEpoch,
      },
    },
  } as unknown as ProgramAccountInfo<StakeAccountParsed>
}

describe('Merge state key of stake accounts', () => {
  // without history entries the stake program treats a delegation as fully (de)activated
  const noHistory: StakeHistoryEntry[] = []

  it('groups fully active, fully deactivated and initialized stake by state', () => {
    expect(mergeStateKey(stakeAccount(2, U64_MAX), EPOCH, noHistory)).toBe(
      'active',
    )
    expect(mergeStateKey(stakeAccount(2, new BN(5)), EPOCH, noHistory)).toBe(
      'inactive',
    )
    expect(mergeStateKey(stakeAccount(null, null), EPOCH, noHistory)).toBe(
      'initialized',
    )
  })

  it('gives activating and deactivating stake a group of its own', () => {
    const activating = stakeAccount(Number(EPOCH), U64_MAX)
    const deactivating = stakeAccount(2, new BN(Number(EPOCH)))
    expect(mergeStateKey(activating, EPOCH, noHistory)).toBe(
      activating.publicKey.toBase58(),
    )
    expect(mergeStateKey(deactivating, EPOCH, noHistory)).toBe(
      deactivating.publicKey.toBase58(),
    )
  })

  it('keeps stake still warming up after its activation epoch out of the active group', () => {
    // cluster activating far above the warmup rate: the stake activates over several epochs
    const sol = 1_000_000_000n
    const busyHistory: StakeHistoryEntry[] = [10n, 11n].map(epoch => ({
      epoch,
      effective: 1_000n * sol,
      activating: 1_000_000n * sol,
      deactivating: 0n,
    }))
    const warming = stakeAccount(10, U64_MAX)
    const warmingToo = stakeAccount(10, U64_MAX)

    expect(mergeStateKey(warming, EPOCH, busyHistory)).toBe(
      warming.publicKey.toBase58(),
    )
    expect(mergeStateKey(warmingToo, EPOCH, busyHistory)).not.toBe(
      mergeStateKey(warming, EPOCH, busyHistory),
    )
    expect(mergeStateKey(stakeAccount(2, U64_MAX), EPOCH, busyHistory)).toBe(
      'active',
    )
  })
})
