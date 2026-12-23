# Validator Bonds On-Chain Program

## Workflow and on-chain data

![Solana Accounts used within the contract](../../resources/diagram/accounts.png)

### Detailed description

1. The `Config` account is managed by the administrator.
   - The administrator configures the timeout for `WithdrawRequest`, and defines the time for availability to claim `Settlement`.
   - The administrator configures the `operator authority` and the `emergency pause authority`.
   - The operator authority manages the creation of settlements, funding settlements, and withdrawing non-delegated `StakeAccounts`.
   - The emergency pause authority may pause the contract with the `emergency pause` action.

2. The `Bond` account is created by validators and is strictly linked to a `VoteAccount`.
   - The `Bond` account may be created in either _permissioned_ mode or _permission-less_ mode.
     1. For _permissioned_ mode, the validator signs with their `validator identity` and configures the `bond authority`. The `bond authority` then has permission to make configuration changes and request fund withdrawals.
     2. For _permission-less_ mode, the bond account is created first, and additional operations are necessary to set up the `bond authority`.
   - Funding the `Bond` means depositing a [`StakeAccount`](https://github.com/solana-labs/solana/blob/v1.18.2/runtime/src/stake_account.rs#L19) under the Validator Bonds program.
     - To fund a [`StakeAccount`](https://github.com/solana-labs/solana/blob/v1.18.2/runtime/src/stake_account.rs#L19), it must be delegated (field [`node_pubkey`](https://github.com/solana-labs/solana/blob/v1.18.2/sdk/program/src/vote/state/mod.rs#L287)) to the same [`VoteAccount`](https://github.com/solana-labs/solana/blob/367f489f632d6be0fd93e95cc2c5b7202515fe6e/vote/src/vote_account.rs#L32) as the `Bond` was created with.
     - Upon funding the `StakeAccount`, withdrawer and staker authorities are [assigned under the program's PDA address](#stake-account-authorities-transitions).
     - The `Bond` is linked to one `VoteAccount`. The `StakeAccount` is delegated to a `VoteAccount`. The Validator Bond program never changes the delegation of the funded `StakeAccount`. The linking of the `StakeAccount` to `Bond` is done using the delegated `VoteAccount` pubkey from the `StakeAccount`.
     - The number of lamports credited to the `StakeAccount` is considered the funded
       amount for the `Bond`. The funded amount will likely increase over time
       (when no protected events occur) as the `StakeAccount` is delegated
       and earns Solana inflation rewards.
   - Lamports mistakenly transferred directly to the `Bond` account address can be swept
     onto an existing bond-funded `StakeAccount` with the permission-less
     [`refund bond balance`](./src/instructions/bond/refund_bond_balance.rs) operation.
     The swept lamports count into the funded amount but are not delegated stake —
     a partial `Bond` withdrawal may fail when splitting such a `StakeAccount`;
     a withdraw request of at least the `StakeAccount` lamports takes it whole and always works.
   - A `StakeAccount` whose withdrawer authority is the `Bond` account address can be funded
     to that `Bond` with the permission-less
     [`fund bond self owned`](./src/instructions/bond/fund_bond_self_owned.rs) operation.

3. The `ProductBond` accounts are PDAs linked to the Bond account. They define configuration options that
   can be flexibly added, removed, or modified by adjusting separate PDA accounts.

4. Withdrawing funded `Bond` is permitted to the validator,
   the owner of the `bond authority`.
   The withdrawal is delayed by a factor configured in `Config` as [`withdraw_lockup_epochs`](./src/state/config.rs#L17). The withdrawal process comes as a two-step process.
   1. Validator [initiates](./src/instructions/withdraw/init_withdraw_request.rs) a [`WithdrawRequest`](./src/state/withdraw_request.rs).
      - The withdraw request is created with the number of lamports that the validator plans to withdraw from the `Bond`.
      - ([The requested amount](./src/state/withdraw_request.rs#L17)) is no longer considered as funded.
   2. When the timeout of withdraw lockup epochs elapses, the validator may execute
      [`claim withdraw request operation`](./src/instructions/withdraw/claim_withdraw_request.rs)
      that sets the stake account's withdrawer and staker authorities to the withdrawer account
      provided in the instruction (typically a validator-controlled address).
   - The `WithdrawRequest` can be [cancelled](./src/instructions/withdraw/cancel_withdraw_request.rs) (account deleted) at any time.

5. Operator authority creates a `Settlement` (represented by an on-chain account) when a protected event happens.
   The protected event is established for under-performing validators, usually once per epoch when network inflation rewards are distributed.
   The operator calculates losses against standard validator performance in the epoch; these losses are recorded in the form of a merkle tree
   per `VoteAccount`, and a `Settlement` with a merkle root is created on-chain. The merkle tree contains the list of creditors and their entitlements to the protected event.
   - Operator authority funds the `Settlement` with amount of lamports equal to the sum of losses recorded in the merkle tree.
     - The funding instruction assigns the bonds funded `StakeAccounts` under `Settlement` by assigning their staker authority
       under derived `Settlement's` staker PDA.
     - `StakeAccounts` funded to a `Settlement` cannot be used for withdrawing funded `Bond`
     - Funding `StakeAccount` to `Settlement` deactivates the `StakeAccount` to make it possible to withdraw the lamports
     - _Expectation:_ To fully used the whole amount of lamports funded under the bond program by the validator
       the operator is required to merge all the `StakeAccounts` of the validator (delegated to the same `VoteAccount`)
       first and then fund such `StakeAccount` into `Settlement`. And the instruction is then capable to split `StakeAccount`
       with spill amount when needed.
   - The creditor may claim the calculated amount from the `Settlement`.
     From V2 there is created a bitmap structure on-chain named `SettlementClaims` that is created on-chain as a side-car to `Settlement` account.
     When the protected event has already been claimed by the creditor the bitmap is updated to reflect the claim.
   - The `Settlement` may be claimed only for a limited number of epochs, which is configured by the admin authority in `Config`.
     After the elapsed time, the `Settlement` can be closed, and nothing more can be claimed.
     - When the claim time availability elapses, the `Settlement` account can be closed, and the account rent is withdrawn.
   - The claiming instruction requires a `StakeAccount` that was funded under `Settlement`
     (withdrawer authority is Bonds withdrawer PDA, staker authority is Settlement staker PDA)
     and that has been waited for being deactivated. Then the lamports can be withdrawn into a destination
     `StakeAccount` which is determined by merkle tree creditor record.
     Intentionally the claim instruction does not check what [state](https://github.com/solana-labs/solana/blob/v1.18.2/sdk/program/src/stake/state.rs#L138) is the `StakeAccount` in.

6. There are few operations dedicated to `StakeAccount` management.
   - After closing the `Settlement` the un-claimed `StakeAccounts` may be
     - reset (in case of delegated ones); permission-less operation
     - withdrawn (in case of non-delegated in `Initialized` state ones); permissioned by operator authority
   - Any two `StakeAccounts` may be merged into single one when they consists of the same withdrawer authority,
     staker authority and they are both delegated to the same `VoteAccount`. Permission-less operation.

### Stake Account authorities transitions

**Invariant:**

- one `Bond` account per `VoteAccount`
- the Validator Bonds **never** changes the `StakeAccount` [delegation](https://github.com/solana-labs/solana/blob/master/sdk/program/src/stake/state.rs#L599) to any `VoteAccount`

**Derived addresses:**

- _Bonds withdrawer PDA_ is an address derived from `Config`
- _Settlement staker PDA_ is an address derived from `Settlement`

| Stake Account State                    | Withdrawer authority  | Staker authority      |
| -------------------------------------- | --------------------- | --------------------- |
| Owned by validator (not funded)        | _validator authority_ | _validator authority_ |
| Funded to bonds program                | Bonds withdrawer PDA  | Bonds withdrawer PDA  |
| Funded to settlement (protected event) | Bonds withdrawer PDA  | Settlement staker PDA |
| Reset (on settlement close)            | Bonds withdrawer PDA  | Bonds withdrawer PDA  |
| Settlement withdraw request claimed    | _validator authority_ | _validator authority_ |

### Security concerns

#### Operator authority has pretty much full control over the deposited funds

To mitigate the potential misuse of funds by a malicious operator, we implement the following measure:

The admin authority can utilize the `slots_to_start_settlement_claiming` option within the `Config` account to control when the claiming of settlements (i.e., withdrawing from settlements) may commence. This allows for the postponement of the claiming period for several slots after the settlement is created.

In the event that the operator authority's hot wallet key is compromised, the admin authority gains time until the `slots_to_start_settlement_claiming` period elapses to switch the operator authority to another wallet and manage the cancellation of any unauthorized settlements.

The delay counts from `init_settlement` only; `fund_settlement` records no slot and adds no delay. Once the delay of a settlement has elapsed, the operator can fund it and claim from it in the same transaction: inactive stake is paid out at once, active stake from the next epoch. The admin's time to react therefore starts when an unauthorized settlement is created, an event that moves no funds and looks like any legitimate `init_settlement`. Monitoring must alert on every on-chain settlement that is not in the expected settlement list (`verify-settlement` reports these as unknown settlements, funded or not) and run often enough that the admin can act well within `slots_to_start_settlement_claiming`.

**IMPORTANT:** If the admin authority is held under a multisig or DAO management system, it must be positioned for immediate transaction execution to implement changes once all required signatures are obtained.

## Deployment

```sh
VERSION='v'`grep version programs/validator-bonds/Cargo.toml | sed 's/.*"\([^"]\+\)".*/\1/'`
echo "Building version $VERSION"
# mainnet deploys only SBPF v3 (SIMD-0500); rebuild releases up to v2.3.0 with --arch v0
anchor build --verifiable --arch v3 --tools-version v1.54 --ignore-keys \
  --env "GIT_REV=`git rev-parse HEAD | cut -c1-7`" --env "GIT_REV_NAME=${VERSION}"

# 1. DEPLOY
## deploy (devnet, hot wallet upgrade)
solana program deploy -v -ud \
   --program-id vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4 \
   -k [fee-payer-keypair] \
   --upgrade-authority [path-to-keypair] \
   ./target/verifiable/validator_bonds.so

# deploy (mainnet, SPL Gov authority multisig, governance 7iUtT...wtBZY)
# NOTE: `--with-compute-unit-price --use-rpc --use-quic` fixing the congestion of the network
solana -um -k [fee-payer-keypair] \
    program write-buffer target/verifiable/validator_bonds.so \
    --with-compute-unit-price 10 \
    --use-rpc --use-quic
solana -um -k [fee-payer-keypair] \
    program set-buffer-authority \
    --new-buffer-authority 6YAju4nd4t7kyuHV6NvVpMepMk11DgWyYjKVJUak2EEm <BUFFER_PUBKEY>


# 2. IDL UPDATE, Program Metadata account written via `npx @solana-program/program-metadata` (anchor 1.x)
# NOTE: only the program upgrade authority writes the canonical IDL; `idl init` and `idl upgrade` run the same write
#       the legacy anchor IDL account Du3XrzTNqhLt9gpui9LUogrLqCDrVC2HrtiNXHSJM58y is not updated anymore
## publish IDL (devnet, hot wallet)
anchor idl upgrade --provider.cluster devnet \
  --provider.wallet [upgrade-authority-and-fee-payer-keypair] \
  -f ./target/idl/validator_bonds.json vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4

## publish IDL (mainnet, spl gov)
anchor idl create-buffer --provider.cluster mainnet --provider.wallet [fee-payer-keypair] \
  -f target/idl/validator_bonds.json
anchor idl set-buffer-authority --provider.cluster mainnet --provider.wallet [fee-payer-keypair] \
  --new-authority 6YAju4nd4t7kyuHV6NvVpMepMk11DgWyYjKVJUak2EEm <BUFFER_PUBKEY>
# the write from the buffer is signed by the upgrade authority: export it and submit via SPL Governance (as in 4.b, 4.c)
# or insert the base64 transactions as is: `spl-governance-cli proposal insert-transactions <proposal> -t <base64...>`
# --format json is required: a --buffer write has no file extension, so the format defaults to none
npx --yes --package=@solana-program/program-metadata@0.11.0 program-metadata \
  write idl vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4 --buffer <BUFFER_PUBKEY> --format json \
  --rpc https://api.mainnet-beta.solana.com -k [fee-payer-keypair] \
  --export 6YAju4nd4t7kyuHV6NvVpMepMk11DgWyYjKVJUak2EEm --export-encoding base64 \
  --single-extend-per-tx


# 3. check verifiable deployment with solana-verify (<BUFFER_PUBKEY> can be verified as well)
VERSION='v'`grep version programs/validator-bonds/Cargo.toml | sed 's/.*"\([^"]\+\)".*/\1/'`
COMMIT_HASH=`git rev-parse HEAD | cut -c1-7`
# the image `anchor build --verifiable` uses; solana-verify builds with its default tools v1.54
solana-verify -um verify-from-repo https://github.com/marinade-finance/validator-bonds \
  --library-name validator_bonds \
  --base-image quay.io/ottersec/anchor:v1.2.1 --arch v3 \
  --program-id vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4 --commit-hash "${COMMIT_HASH}" \
  -- --config env.GIT_REV=\'${COMMIT_HASH}\' --config env.GIT_REV_NAME=\'${VERSION}\'

# 3.b verify with local commit
VERSION='v'`grep version programs/validator-bonds/Cargo.toml | sed 's/.*"\([^"]\+\)".*/\1/'`
COMMIT_HASH=`git rev-parse HEAD | cut -c1-7`
solana-verify build --library-name validator_bonds \
  --base-image quay.io/ottersec/anchor:v1.2.1 --arch v3 \
  -- --config env.GIT_REV=\'${COMMIT_HASH}\' --config env.GIT_REV_NAME=\'${VERSION}\'
solana-verify get-executable-hash target/deploy/validator_bonds.so
solana-verify -um get-program-hash vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4
# -- or --
solana-verify -um get-buffer-hash <BUFFER_PUBKEY>

# 4 upload the  Verified Build via OtterSec API
# need to upload PDA verified build data account on-chain signed with upgrade authority
# see https://solana.com/docs/programs/verified-builds#how-to-verify-your-program-when-its-controlled-by-a-multisig-like-squads
# 4.a generate PDA transaction
VERSION='v'`grep version programs/validator-bonds/Cargo.toml | sed 's/.*"\([^"]\+\)".*/\1/'`
COMMIT_HASH=`git rev-parse HEAD | cut -c1-7`
echo "Verification version $VERSION, commit hash $COMMIT_HASH"
solana-verify -um export-pda-tx https://github.com/marinade-finance/validator-bonds \
  --library-name validator_bonds --program-id vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4 \
  --base-image quay.io/ottersec/anchor:v1.2.1 --arch v3 \
  --commit-hash "${COMMIT_HASH}" --uploader 6YAju4nd4t7kyuHV6NvVpMepMk11DgWyYjKVJUak2EEm --encoding base64 \
  -- --config env.GIT_REV=\'${COMMIT_HASH}\' --config env.GIT_REV_NAME=\'${VERSION}\'

# 4.b convert the base64 transaction to SPL Governance compatible format
#     see https://chalda.cz/solana-tx
# 4.c submit the transaction via SPL Governance UI
# 4.d submit remote verification job to OtterSec API
solana-verify remote submit-job --program-id vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4 \
  --uploader 6YAju4nd4t7kyuHV6NvVpMepMk11DgWyYjKVJUak2EEm
```

### Program buffer workflow

`.github/workflows/program-buffer.yml` prepares an upgrade proposal from GitHub Actions with the shared workflow of
[marinade-finance/.github](https://github.com/marinade-finance/.github): it builds `ref` verifiably, writes the program
and IDL buffers, hands them to the governance and renders the proposal with the steps voters use to check it.
`.github/program-buffer.toml` holds the build settings, read at the built ref. The caller passes the same values as
inputs: a key the file sets wins, and a key it omits falls back to the input (every key, at the release tags so far,
which have no file), so change both together. The file pins the image, `arch` and the `cargo-args` that bake `GIT_REV`
(`{commit_short}`, the first 7 characters of the commit, as the steps above cut it) and `GIT_REV_NAME` into
security_txt; the verified-build record stores those arguments, so a rebuild of a workflow release matches. Tags up to
v2.3.0 do not reproduce through the workflow: v2.3.0 baked the 8-character `d607a311`, so a run of that tag reports a
hash other than mainnet's; verify it with its command in `CHANGELOG.md`. A tag whose file has no `arch` takes the caller's
v3, the only SBPF version mainnet deploys since SIMD-0500, so it no longer matches a v0 deployment.
`.github/workflows/verifiable-build.yml` builds the same image and arch but cannot reproduce a deployment
(security_txt bakes in `GIT_REV`).

Before the first run that is not a dry run, the repository needs (the setup script of the Program Upgrade Ceremony in
internal-docs creates them):

- the environments `program-buffer-write`, `program-buffer-handoff` and `program-buffer-refund`, each with the
  deployment approvers as required reviewers, _Prevent self-review_ on, and deployments from `main` only;
- in each of them, the secrets `PROGRAM_BUFFER_KEYPAIR` (the proposer key, whose address both callers name as
  `proposer:`) and `PROGRAM_BUFFER_RPC_URL`.

```sh
gh workflow run program-buffer.yml -f ref=<TAG> -f dry-run=true
gh workflow run program-buffer.yml -f ref=<TAG> -f dry-run=false -f refund-to=<WALLET>
gh workflow run program-buffer-close.yml -f refund-to=<WALLET>
```

`-f deployed-ref=<TAG>` names the deployed release: the summary lists the commits and files changed from it to `ref`.
Without it, the commit of the program's verified-build record is used when it names this repository.

A dry run builds and compares with mainnet only. A full run then waits for two approvals: `write`, once the proposer
holds what the plan job prints, and `handoff`, which gives the buffers to the governance (the run's summary then lists
the proposal). To stop instead, reject `handoff`; the `refund` approval then follows and closes the buffers. _Program
buffer close_ closes the proposer's buffers and returns its balance when a run is gone.
If `write` is rejected, or its approval expires, after the proposer was funded, nothing cleans up: run
_Program buffer close_ to return the proposer's balance.

Both callers share the `program-buffer` concurrency group with `queue: max`: a run or close dispatched while another is
in progress waits its turn, up to 100 pending, instead of cancelling one already waiting.
