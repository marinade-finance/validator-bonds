# Trident fuzz harness for the validator-bonds program

Instruction-level fuzzing of the on-chain program with [Trident](https://github.com/Ackee-Blockchain/trident)
(`trident-fuzz` 0.13.0-rc.4). The harness is its own cargo workspace (Trident depends on `solana-sdk` 2.x, the program
on 4.x) and drives the compiled program (`.so`, SBPF v0) through Trident's SVM. Trident 0.12.0 cannot run the program:
its SVM leaves every runtime feature off, so `sol_get_sysvar` (how the Solana 4.x crates read Clock and Rent) is not
registered and every instruction that reads a sysvar aborts with `unsupported BPF instruction`. Move to 0.13.0 once
it is released.

- `src/ix.rs` instruction builders (account order from the IDL)
- `src/state.rs` account decoders and stake / vote / Marinade fixture builders
- `src/merkle.rs` merkle tree matching the on-chain verifier
- `src/world.rs` shared state, transaction execution, invariants checked after every transaction
- `src/acts.rs` fuzz actions with per-instruction oracles
- `src/bin/fuzz.rs` the Trident fuzz target (weighted flows, one of them mutates instructions)
- `tests/regressions.rs` deterministic cases: malformed or out-of-range inputs are rejected, pause blocks claims

## Setup

```sh
# Agave 3.1.12 toolchain (provides cargo-build-sbf; platform-tools are downloaded on first use)
mkdir -p ~/.local/solana
curl -sSfL https://release.anza.xyz/v3.1.12/solana-release-x86_64-unknown-linux-gnu.tar.bz2 \
  | tar -xj -C ~/.local/solana --strip-components=1
export PATH=$HOME/.local/solana/bin:$PATH
```

## Build and run

```sh
cd trident-tests
./build-program.sh                      # program -> target/deploy/validator_bonds.so (rerun after program changes)
cargo test --release                    # regression tests
FUZZ_ITERATIONS=5000 FUZZ_CALLS=60 cargo run --release --bin fuzz
```

The harness prints each finding (`FINDING [...]`) as it happens; Trident lists them again with their seeds when the run
ends, with or without a terminal. Replay a failure with the printed seed:

```sh
FUZZ_TRACE=1 TRIDENT_FUZZ_DEBUG=<seed> cargo run --release --bin fuzz
```

Environment variables: `FUZZ_ITERATIONS`, `FUZZ_CALLS` (flow calls per iteration), `TRIDENT_EXIT_CODE_MODE=invariants`
(exit code 99 on a finding; `all` also fails on any program abort, and the program has known aborts, such as overflow
from admin config values near `u64::MAX`), `FUZZ_TRACE=1` (print every transaction outcome), `FUZZ_STATS=<file>`
(per-instruction outcome counts), `FUZZ_IGNORE=<key,key>` (skip named invariants), `FUZZ_FLAG_PANICS=1` (report program
aborts as findings), `FUZZING_METRICS=1 FUZZING_JSON=<file>` (Trident metrics; aborts show in the "Instruction
Panicked" column).

A finding is raised as Trident's `InvariantViolation`: Trident counts it, lists it with its seed when the run ends and
keeps fuzzing. Any other panic in harness code (a failed `expect`, an `assert!`) is a harness bug and ends the run with
a non-zero exit code: 1 in parallel mode, 101 with no message when single-threaded (a `TRIDENT_FUZZ_DEBUG` replay, one
CPU, `FUZZ_ITERATIONS=1`). The `mutated` flow is the exception: its actions run on altered instructions their own checks
do not model, so it keeps only the findings of the generic invariants and discards every other panic, harness panics
included.

## What is checked

After every transaction: failed transactions (including aborts) leave state untouched, lamports are conserved over the
accounts of the instruction, program and stake accounts stay rent exempt, a paused config blocks everything except
config administration, claims upsizing and a settlement cancel by the pause authority, config and bond fields change
only through their instructions, stake delegation never moves to another vote account, stake authorities change only
through the expected instructions, stake funded to a live settlement keeps its lamports until claimed, settlement
counters stay within `max_total_claim` / `max_merkle_nodes` and match the claim bitmap.

Per instruction: privileged instructions succeed only for the right signer and valid state (config, bond, withdraw
request, settlement, stake operations), a claim succeeds only for a leaf of the tree with a valid proof, only once, only
into a destination matching the leaf authorities (and the Marinade stake list for mSOL leaves), moving exactly the
claimed amount, and a fully valid claim is not rejected (admin config values near `u64::MAX` are out of scope). A
bond refund (after stray lamports land on the bond account) fails with the exact error the program's check order gives
and otherwise moves exactly the lamports above rent exempt onto the stake, leaving both accounts' data unchanged.
