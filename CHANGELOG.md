# Changelog

All notable changes to this project will be documented in this file. See [standard-version](https://github.com/conventional-changelog/standard-version) for commit guidelines.

---

## ⚠️ IMPORTANT NOTICE ⚠️

### 📍 ALL OTHER CHANGES IN TS CLI&SDK AFTER v2.2.0 ARE MOVED TO GIT TAGS AND RELEASES ON GITHUB

---

## contract release v2.5.0 (unreleased)

### Changes

- New permissionless instruction `fund_bond_self_owned`: a stake account whose withdrawer authority is the bond account address is handed (staker and withdrawer) to the bonds withdrawer authority and becomes funding of that bond. Same eligibility as `fund_bond` (delegated to the bond's vote account, activating or active, not locked); emits `FundBondEvent` with `stakeAuthoritySigner` set to the bond address. No new error codes, existing instructions and IDL entries are unchanged
- Publish the CLI that calls `fund_bond_self_owned` from `refund-bond-balance` only after the program upgrade: against the older program its refund transaction fails for every bond that holds a stake account whose withdrawer is the bond

## contract release v2.4.0 (2026-12-21)

### Breaking updates

- `FundSettlementEvent`, `ClaimSettlementV2Event`, `CloseSettlementEvent` and `CancelSettlementEvent` end with a new `settlementEpoch` field, the epoch the settlement was created for; event discriminators are unchanged ([PR#192](https://github.com/marinade-finance/validator-bonds/pull/192)). Anchor TS and codama decoders of the old layout ignore the extra bytes; a strict Rust borsh decode (`try_from_slice`) fails with "Not all bytes read", so Rust indexers must update. Decoders of the new layout misread pre-upgrade events: Anchor returns `settlementEpoch` 0, codama throws; treat 0 as not present and take `epochCreatedFor` from the `InitSettlementEvent` of the same `settlement`, not the event slot (claims and closes run epochs later).
- `merge_stake` requires the destination stake account to hold at least as many lamports as the source, otherwise it fails with the new error `MergeDestinationSmallerThanSource` (6087), appended last. Callers of `merge_stake` (and of the CLI `merge-stake`) pass the larger account as the destination; the settlement pipelines and the SDK `orchestrateWithdrawDeposit` pick the larger account as the merge destination.

### Changes

- New permissionless instruction `refund_bond_balance`: moves the lamports of the bond account above its rent-exempt minimum onto a stake account funded to the same bond (not funded to a settlement, delegated to the bond's vote account, not locked, activating or active); emits `RefundBondBalanceEvent`. New error `RefundBondBalanceNoExcessLamports` (6083). The moved lamports are not delegated: a `claim_withdraw_request` from that stake account has to take the whole account, or at least the moved lamports plus the minimum delegation (1 SOL) and the stake rent; a smaller claim fails in the stake program with `InsufficientDelegation`. The excess is measured against the current rent, so a bond account created under a higher rent holds a small excess that the instruction moves as well
- `fund_settlement` funds underwater, inactive and small stake accounts, and stake accounts of a bond whose vote account is closed (README, Known constraints)
- New error `StakeAccountNotBigEnoughToFund` (6084), appended last; a stake account exactly at the minimal size fails with it instead of funding 0 lamports
- `fund_settlement` and `reset_stake` no longer return `InvalidVoteAccountProgramId` (6004) for a vote account not owned by the vote program
- `reset_stake` returns the stake without re-delegating it when the vote account is closed
- `fund_settlement` and `fund_bond` log the funded lamports
- `init_withdraw_request`, `claim_withdraw_request`, `cancel_withdraw_request` and `configure_bond` no longer return `InvalidVoteAccountProgramId` (6004); the bond authority can act when the vote account is closed
- New error `ArithmeticOverflow` (6085), appended last; `fund_settlement` returns it instead of panicking when `max_total_claim` overflows its amount math
- `fund_settlement` returns `SettlementExpired` (6023) for a settlement past its claim window
- New error `SettlementEpochInFuture` (6086), appended last; `init_settlement` rejects an epoch after the current one
- `cancel_settlement` pays the rent and the split rent to the accounts its signer passes and emits them; `close_settlement_v2` still requires the stored collectors
- `cancel_settlement` signed by the pause authority is not blocked by the emergency pause; the operator still is
- `reset_stake` returns a stake account below rent plus `minimum_stake_lamports` without re-delegating it instead of failing with `InsufficientDelegation`

### Deployment

- The first sBPF v3 release: mainnet deploys only v3 since SIMD-0500; verify it with `--arch v3`

## contract release v2.3.0 (2026-10-30)

- address: [`vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4`](https://explorer.solana.com/address/vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4)
- tag: [`contract-v2.3.0`](https://github.com/marinade-finance/validator-bonds/releases/tag/contract-v2.3.0), commit: [`d607a31`](https://github.com/marinade-finance/validator-bonds/commit/d607a3115deabb665faa3417f9d31c887ca9c538),
- branch: [`merge-stake-activation-guard`](https://github.com/marinade-finance/validator-bonds/tree/merge-stake-activation-guard), the deployed build predates the squash merge of [PR#558](https://github.com/marinade-finance/validator-bonds/pull/558)
- SPL Governance proposal: [`9wiVP...RCiR`](https://v2.realms.today/dao/899YG3yk4F66ZgbNWLHriZHTXSKk9e1kvsKEquW7L6Mo/proposal/9wiVPXMjs4sKQbtTfz8GQVwQL3tLVDLLTHPQnqrXRCiR/instructions)
- tx:
  - program upgrade: [`31q5y...VAUS`](https://explorer.solana.com/tx/31q5y3UnUMmcdskWptLQxtCmEQ7Z9c6kc1pCKMssJc678M6xng9rM8oFm7eYV8JmDNCSZJt2gPUDSffTJbbpVAUS)
  - IDL metadata write: [`38Kke...TAY`](https://explorer.solana.com/tx/38Kke7WV6qjTcF61x9XqNWLLqeozdxjvkha6avW7Rcw6jMxx7VEhfPv5UCCPvavo5BFd13GwP2FeVv5DxBrB7TAY), [`vUfQE...45G7`](https://explorer.solana.com/tx/vUfQEJbE7vqg7q9GF9sHjC9qtuNV1igpvRCwm31UBMPShLgUJwkGBcPBDVB7SjKDz4CuMiTy7DrJ8vehLit45G7)
- solana-verify command (anchor 1.x `verify` no longer takes `-p`/`--env`):
  ```
  solana-verify -um verify-from-repo https://github.com/marinade-finance/validator-bonds \
    --library-name validator_bonds \
    --base-image quay.io/ottersec/anchor:v1.2.1 \
    --program-id vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4 --commit-hash d607a3115deabb665faa3417f9d31c887ca9c538 \
    -- --config env.GIT_REV=\'d607a311\' --config env.GIT_REV_NAME=\'v2.3.0\'
  ```

### Breaking updates

- `ClaimSettlementV2` instruction takes two optional accounts, `marinadeLiquidState` and `marinadeLiquidStakeList`, after `stakeProgram`, so `eventAuthority` and `program` move to indexes 12 and 13. Claim clients built for the old account list fail every claim against this program, and new clients fail against the old one. The program upgrade, the `claim-settlement` binary, SDK 3.0.0 and codama 5.0.0 ship in one release window.

### Changes

- Anchor update to 1.2.1 ([PR#525](https://github.com/marinade-finance/validator-bonds/pull/525))
- Leaves whose withdrawer is the Marinade liquid withdraw authority can be claimed only into a stake account on the liquid stake list (README, Known constraints)
- `merge_stake` rejects merging stakes of different deactivation state
- `reset_stake` skips re-delegation of a stake that is not deactivated
- `close_settlement_v2` and `cancel_settlement` refund the split rent only from a stake funded to the settlement
- `cancel_settlement` checks the split rent collector
- `fund_settlement` rejects overwriting the split rent collector

## contract release v2.2.1 (2025-04-02)

- address: [`vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4`](https://explorer.solana.com/address/vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4)
- tag: [`contract-v2.2.1`](https://github.com/marinade-finance/validator-bonds/releases/tag/contract-v2.2.1), commit: [`1989b66`](https://github.com/marinade-finance/validator-bonds/commit/1989b662d235c45961c41fbc9be9b4a86f70fe45),
- tx: [`6499GiybJMXYDp6DuuJMe1kohrFpZ57YQxvNDfafmVDVpkPhDoAp5qW3PrDYWfkD2xw5Qtcmp7MyFfzkvevf68gg`](https://explorer.solana.com/tx/6499GiybJMXYDp6DuuJMe1kohrFpZ57YQxvNDfafmVDVpkPhDoAp5qW3PrDYWfkD2xw5Qtcmp7MyFfzkvevf68gg)
- anchor verify command:
  ```
  git checkout 1989b66 &&\
  anchor verify  --provider.cluster mainnet -p validator_bonds \
    --env "GIT_REV=`git rev-parse --short HEAD`" --env 'GIT_REV_NAME=v2.2.1' vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4
  ```

### Changes

- Fix vote account parsing for vote accounts in V4 based on [SIMD-0185](https://github.com/solana-foundation/solana-improvement-documents/blob/main/proposals/0185-vote-account-v4.md)

## contract release v2.2.0 (2025-12-12)

- address: [`vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4`](https://explorer.solana.com/address/vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4)
- tag: [`contract-v2.2.0`](https://github.com/marinade-finance/validator-bonds/releases/tag/contract-v2.2.0), commit: [`8254dcca`](https://github.com/marinade-finance/validator-bonds/commit/8254dcca),
- tx: [`2QGWr...pmvyy`](https://explorer.solana.com/tx/2QGWrEwiXoRXjUGMWE2VcRs31ogj3YGFxEo6MFoYr2PiySQqa8bQfLF1se45cmmuF2ipjhx17QTRVw6ALgzpmvyy)
- anchor verify command:
  ```
  git checkout 8254dcca &&\
  anchor verify  --provider.cluster mainnet -p validator_bonds \
    --env "GIT_REV=`git rev-parse --short HEAD`" --env 'GIT_REV_NAME=v2.2.0' vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4
  ```

### Changes

- Anchor update to 0.31.1 ([PR#295](https://github.com/marinade-finance/validator-bonds/pull/295))
- Removal of zero lamports check on reset of unclaimed stake accounts: ([PR#303](https://github.com/marinade-finance/validator-bonds/pull/303))
- Realloc to zero new data: ([PR#298](https://github.com/marinade-finance/validator-bonds/pull/298))
- Stake can be reset for non-existing vote account ([PR#297](https://github.com/marinade-finance/validator-bonds/pull/297))
- Adding configuration PDA config accounts to be able to manage multiple configurations: ([PR#297](https://github.com/marinade-finance/validator-bonds/pull/297))

## TS CLI&SDK [2.2.0](https://github.com/marinade-finance/validator-bonds/compare/v2.1.10...v2.2.0) (2025-09-24)

### Updates

- dependencies: bump dependency versions of 3rd party libraries
- dependencies: update `@marinade.finance/*` libraries based on internal refactoring

## TS CLI&SDK [2.1.10](https://github.com/marinade-finance/validator-bonds/compare/v2.1.9...v2.1.10) (2025-09-02)

### Updates

- cli: `show-bond` command to display the bond information when provided validator identity address

## TS CLI&SDK [2.1.9](https://github.com/marinade-finance/validator-bonds/compare/v2.1.8...v2.1.9) (2025-07-26)

### Fixes

- cli: adding `--compute-unit-limit` parameter to redefine the compute unit limit for the transaction
- cli: increase compute unit limit for `fund-bond-sol` command to `200_000`

## TS CLI&SDK [2.1.8](https://github.com/marinade-finance/validator-bonds/compare/v2.1.7...v2.1.8) (2025-06-06)

### Updates

- cli: `configure-bond`, `init-bond`, `show-bond` addition of `--max-stake-wanted` parameter
  as the bidding auction now supports this option again

## TS CLI&SDK [2.1.7](https://github.com/marinade-finance/validator-bonds/compare/v2.1.6...v2.1.7) (2025-06-03)

### Fixes

- cli: institutional CLI implements withdraw request management
- cli: `show` command prints address of configure bonds token mint that is used for permission-less configuration
- cli: institutional CLI `show-bond` provides information on withdraw request

## TS CLI&SDK [2.1.6](https://github.com/marinade-finance/validator-bonds/compare/v2.1.5...v2.1.6) (2025-04-25)

### Fixes

- cli: `--cpmpe` configuration for init and config of bond is relevant only for non-institutional CLI variant

## TS CLI&SDK [2.1.5](https://github.com/marinade-finance/validator-bonds/compare/v2.1.4...v2.1.5) (2025-03-11)

### Fixes

- cli: `fund-bond-sol` fixing wrong rounding of input SOL parameter

## TS CLI&SDK [2.1.4](https://github.com/marinade-finance/validator-bonds/compare/v2.1.3...v2.1.4) (2025-02-28)

### Fixes

- cli: `claim-withdraw-request` fixing stake account merge issue
  `Transaction simulation failed: Error processing Instruction 2: custom program error: 0x5.`

## TS CLI&SDK [2.1.3](https://github.com/marinade-finance/validator-bonds/compare/v2.1.2...v2.1.3) (2025-02-19)

### Updates

- cli: `configure-bond`, `init-bond`, `show-bond` removal of `--max-stake-wanted` parameter
  as the bidding auction stopped supporting this option

## TS CLI&SDK [2.1.2](https://github.com/marinade-finance/validator-bonds/compare/v2.1.1...v2.1.2) (2025-02-04)

### Updates

- cli: `fund-bond-sol` subcommand provides a way to fund bond directly from the user's wallet without a need to manually create a stake account
- cli institutional: creating a new package `@marinade.finance/validator-bonds-cli-institutional` where functionality is based on
  the original `validator-bonds-cli` while streamlining the experience to focus strictly on managing bond accounts

## TS CLI&SDK [2.1.1](https://github.com/marinade-finance/validator-bonds/compare/v2.1.0...v2.1.1) (2025-02-04)

Wrong version, skipped.

## TS CLI&SDK [2.1.0](https://github.com/marinade-finance/validator-bonds/compare/v2.0.6...v2.1.0) (2025-02-04)

Issue with published deployment.

## TS CLI&SDK [2.0.6](https://github.com/marinade-finance/validator-bonds/compare/v2.0.5...v2.0.6) (2025-01-13)

### Fixes

- cli: `claim-withdraw-request` to work correctly with `--stake-account`

## TS CLI&SDK [2.0.5](https://github.com/marinade-finance/validator-bonds/compare/v2.0.4...v2.0.5) (2025-01-09)

### Updates

- cli: `claim-withdraw-request` to having option `--stake-account` forcing to claim particular account ([PR#158](https://github.com/marinade-finance/validator-bonds/pull/158))

## TS CLI&SDK [2.0.4](https://github.com/marinade-finance/validator-bonds/compare/v2.0.3...v2.0.4) (2024-10-08)

### Updates

- cli: `bond-address` to display address of withdraw request for the bond ([PR#128](https://github.com/marinade-finance/validator-bonds/pull/128))
- cli: `claim-withdraw-request` to work with addresses of stake accounts ([PR#123](https://github.com/marinade-finance/validator-bonds/pull/123))

### Fixes

- cli: handle better errors when bond or withdraw request exist on chain on init ([PR#122](https://github.com/marinade-finance/validator-bonds/pull/122))
- cli: `show-event` to correctly parse cpi event data of the contract ([PR#118](https://github.com/marinade-finance/validator-bonds/pull/118))
- sdk: `configureConfig` to accept `0` as a valid value ([PR#105](https://github.com/marinade-finance/validator-bonds/pull/105))

## contract release v2.1.0 (2024-10-03)

- address: [`vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4`](https://explorer.solana.com/address/vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4)
- tag: [`contract-v2.1.0`](https://github.com/marinade-finance/validator-bonds/releases/tag/contract-v2.1.0), commit: [`4a5b009`](https://github.com/marinade-finance/validator-bonds/commit/4a5b009),
- tx: [`5Thoyave21LckBdbVDsAehaVHcR43werbJsz6QJurFxux3tnpqKfVKY2T5Ytc7B8L6cSq29U5pRjK8L8sRtQqMG9`](https://explorer.solana.com/tx/5Thoyave21LckBdbVDsAehaVHcR43werbJsz6QJurFxux3tnpqKfVKY2T5Ytc7B8L6cSq29U5pRjK8L8sRtQqMG9)
- anchor verify command:
  ```
  git checkout 4a5b009 &&\
  anchor verify  --provider.cluster mainnet -p validator_bonds \
    --env "GIT_REV=`git rev-parse --short HEAD`" --env 'GIT_REV_NAME=v2.1.0' vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4
  ```

### Breaking updates

- Removal of instructions related to version `v1`:
  `closeSettlement`, `closeSettlementClaim`, `claimSettlement` ([PR#109](https://github.com/marinade-finance/validator-bonds/pull/109))
- Update `FundSettlement` instruction to handle non-delegated lamports. Input accounts were changed. ([PR#77](https://github.com/marinade-finance/validator-bonds/pull/77))

## TS CLI&SDK [2.0.3](https://github.com/marinade-finance/validator-bonds/compare/v2.0.2...v2.0.3) (2024-08-30)

### Updates

- possible to use long version of `-u` parameter that is `--url` to define rpc url address
- `show-bond` to display number of SOLs locked in bond

### Fixes

- `show-bond` fix the way how field `amountToWithdraw` is calculated

## TS CLI&SDK [2.0.2](https://github.com/marinade-finance/validator-bonds/compare/v2.0.1...v2.0.2) (2024-08-26)

### Updates

- `claim-withdraw-request` not throwing error on already claimed request

### Fixes

- `claim-withdraw-request` make possible to claim a bond with an `activating` stake account
  when other funded accounts are already `active`

## TS CLI&SDK [2.0.1](https://github.com/marinade-finance/validator-bonds/compare/v2.0.0...v2.0.1) (2024-08-05)

### Updates

- `fund-bond` to show information and not an error when funding stake account is already funded
- `show-bond` to accept stake account address and showing delegated voter
  as base for PDA bond account address
- `show-settlement` to better format merkle tree root data

## TS CLI&SDK [2.0.0](https://github.com/marinade-finance/validator-bonds/compare/v1.5.3...v2.0.0) (2024-07-11)

### Breaking

- CLI and SDK updated to be aligned with changes in contract `v2.0.0`

### Updates

- added command `bond-address` to show PDA based on vote account address and config account address
- `show-bond` does not show information about funded stake account by default,
  parameter `--with-funding` has to be used explicitly

### Fixes

- `show-bond` fix on showing negative number after floating point when withdraw amount is bigger than available bond amount

## contract release v2.0.0 (2024-07-11)

- address: [`vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4`](https://explorer.solana.com/address/vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4)
- tag: [`contract-v2.0.0`](https://github.com/marinade-finance/validator-bonds/releases/tag/contract-v2.0.0), commit: [`848fc78`](https://github.com/marinade-finance/validator-bonds/commit/848fc78),
- tx: [`2soQznKuK2oJN8671qkUG2hNPcQU8jKEJt8SNWctsfWAJnhZYAT39QVtMQ8LZPeEhBBgASff37UEeDPL6DobdCoC`](https://explorer.solana.com/tx/2soQznKuK2oJN8671qkUG2hNPcQU8jKEJt8SNWctsfWAJnhZYAT39QVtMQ8LZPeEhBBgASff37UEeDPL6DobdCoC)
- anchor verify command:
  ```
  git checkout 848fc78 &&\
  anchor verify  --provider.cluster mainnet -p validator_bonds \
    --env "GIT_REV=`git rev-parse --short HEAD`" --env 'GIT_REV_NAME=v2.0.0' vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4
  ```

### Breaking updates

- `SettlementClaim` account is not about to be used anymore. Deduplication of claiming will not be made with creating the PDA account
  but using bitmap data structure in account `SettlementClaims` ([PR#73](https://github.com/marinade-finance/validator-bonds/pull/73/))

### Updates

- `fund_bond` instruction permits to fund `StakeAccount` in state `Activating` and not only fully activated stake accounts ([PR#74](https://github.com/marinade-finance/validator-bonds/pull/74))
- `claim_settlement` instruction permits to withdraw amount of SOL when exactly matching the size of the `StakeAccount` ([PR#70](https://github.com/marinade-finance/validator-bonds/pull/70))

## TS CLI&SDK [1.5.3](https://github.com/marinade-finance/validator-bonds/compare/v1.5.2...v1.5.3) (2024-06-30)

### Fixes

- `show-bond` fix on SOL units formatting

## TS CLI&SDK [1.5.2](https://github.com/marinade-finance/validator-bonds/compare/v1.5.1...v1.5.2) (2024-06-27)

### Updates

- `init-bond` and `configure-bond` `--max-stake-wanted` works with lamports (not SOLs)

## TS CLI&SDK [1.5.1](https://github.com/marinade-finance/validator-bonds/compare/v1.5.0...v1.5.1) (2024-06-17)

### Updates

- `show-bond` to simplify printing vote account data
- `init-withdraw-request` to limit the creation of the withdraw request to the minimal size of the stake account

## contract release v1.5.0 (2024-06-14)

- address: [`vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4`](https://explorer.solana.com/address/vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4)
- tag: [`contract-v1.5.0`](https://github.com/marinade-finance/validator-bonds/releases/tag/contract-v1.5.0), commit: [`776e0f0`](https://github.com/marinade-finance/validator-bonds/commit/776e0f0),
- tx: [`4hEUA7nz6ysDJ686F3kRgwGpkH3HpiE1jvqvpZ5YeBEEz7ycEA3kkFDZfApV8TqCagFpxXpC9UfSoaXNswH91CGU`](https://explorer.solana.com/tx/4hEUA7nz6ysDJ686F3kRgwGpkH3HpiE1jvqvpZ5YeBEEz7ycEA3kkFDZfApV8TqCagFpxXpC9UfSoaXNswH91CGU)
- anchor verify command:
  ```
  git checkout 776e0f0 &&\
  anchor verify  --provider.cluster mainnet -p validator_bonds \
    --env "GIT_REV=`git rev-parse --short HEAD`" --env 'GIT_REV_NAME=v1.5.0' vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4
  ```

### Updates

- changes in `Config` and `Bond` account, and related instructions, to be possible to configure fields `cpmpe` and `max_stake_wanted`

## TS CLI&SDK [1.5.0](https://github.com/marinade-finance/validator-bonds/compare/v1.3.6...v1.5.0) (2024-06-14)

Versioning skips one major version from 1.4.0 to align with the contract update version.

### Updates

- `configure-config` adds option `--min-bond-max-stake-wanted`, a minimum value for max-stake-wanted field (in lamports) in `Bond` account
- `configure-bond` adds option `--max-stake-wanted`, the maximum stake amount (in SOLs) to be delegated to them
- updates of `show-bond` to provide info on `cpmpe` and `max-stake-wanted` field, listing content of `vote account`
- default CLI error reporting does not print whole exception, to get it printed use `--debug`
- CLI show information about latest available version in the NPM registry when an error occurs

## TS CLI&SDK [1.3.6](https://github.com/marinade-finance/validator-bonds/compare/v1.3.5...v1.3.6) (2024-05-13)

### Updates

- `show-bond` accepts `withdraw request` as address argument
- `init-withdraw-request` accepts parameter `"ALL"` for `--amount`

## TS CLI&SDK [1.3.5](https://github.com/marinade-finance/validator-bonds/compare/v1.3.3...v1.3.5) (2024-05-06)

### Fixes

- CLI: fixing withdraw claim command that was wrongly filtering stake accounts possible for claiming
- fixing issue with CLI bin publishing from 1.3.4

## TS CLI&SDK [1.3.3](https://github.com/marinade-finance/validator-bonds/compare/v1.3.2...v1.3.3) (2024-04-26)

### Fixes

- CLI show uses term `number`for providing info on count of arguments
- bond related commands uses bond and vote account addresses

## TS CLI&SDK [1.3.2](https://github.com/marinade-finance/validator-bonds/compare/v1.3.1...v1.3.2) (2024-04-15)

### Fixes

- CLI help to show global options for subcommands as well

## TS CLI&SDK [1.3.1](https://github.com/marinade-finance/validator-bonds/compare/v1.3.0...v1.3.1) (2024-04-15)

### Fixes

- CLI show-bond to not querying `getEpochInfo` for every loaded stake account,
  mitigating error `Server responded with 429 Too Many Requests`

## TS CLI&SDK [1.3.0](https://github.com/marinade-finance/validator-bonds/compare/v1.2.2...v1.3.0) (2024-04-12)

### Updates

CLI and SDK aligned with contract release v1.4.0

### CLI Features

- `cancel-settlement` command was added

### Fixes

- CLI considers solana config file when loading keypair

## contract release v1.4.0 (2024-04-12)

- address: [`vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4`](https://explorer.solana.com/address/vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4)
- tag: [`contract-v1.4.0`](https://github.com/marinade-finance/validator-bonds/releases/tag/contract-v1.4.0), commit: [`7e6d35e`](https://github.com/marinade-finance/validator-bonds/commit/7e6d35e8337174bfe6fcf2691914ac65427f6095),
- tx: [`BmsU9Zdjt1dPrRckvNknz9kUYQZVFKKWW91nFAoDPAWfEsuSVpZm7EQi6UD4dFJpKLXF4nGYEy6Z69c43qpApgx`](https://explorer.solana.com/tx/BmsU9Zdjt1dPrRckvNknz9kUYQZVFKKWW91nFAoDPAWfEsuSVpZm7EQi6UD4dFJpKLXF4nGYEy6Z69c43qpApgx)
- anchor verify command:
  ```
  git checkout 7e6d35e &&\
  anchor verify  --provider.cluster mainnet -p validator_bonds \
    --env "GIT_REV=`git rev-parse --short HEAD`" --env 'GIT_REV_NAME=v1.4.0' vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4
  ```

## TS CLI&SDK [1.2.1+1.2.2](https://github.com/marinade-finance/validator-bonds/compare/v1.2.0...v1.2.2) (2024-04-09)

### Fixes

- README updates
- bumps of library dependencies
- cli `show-config` to display bonds-withdrawer-authority calculated PDA

## TS CLI&SDK [1.2.0](https://github.com/marinade-finance/validator-bonds/compare/v1.1.12...v1.2.0) (2024-03-19)

### Updates

CLI and SDK aligned with contract release v1.3.0

### CLI Features

- `init-withdraw-request`, `cancel-withdraw-request`, `claim-withdraw-request` commands were added to work with funding and withdrawing stake accounts to Bonds Program
- `mint-bond` command were added to make possible to configure the bond account without signing CLI with validator identity
- `configure-bond` command adjusted to work with `mint-bond` SPL tokens
- `show-bond` adjusted to show funded amounts
- `pause`, `resume` commands for emergency purposes added

### Fixes

- on execution the error `Server responded with 429 Too Many Requests.  Retrying after 1000ms delay...` should not be failing the commands anymore

## contract release v1.3.0 (2024-03-08)

- address: [`vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4`](https://explorer.solana.com/address/vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4)
- tag: [`contract-v1.3.0`](https://github.com/marinade-finance/validator-bonds/releases/tag/contract-v1.3.0), commit: [`776b1b7`](https://github.com/marinade-finance/validator-bonds/commit/776b1b7d76ccee204e938cd6572e4c40281146d4),
- tx: [`4a6LZFT1CzBSpCGY6SUcw1MPwxKVXt7h2Z4J21MSrH5uKmXnNmXQtMzpJt4oPTKbjXDGzpZyHrAUMxsHkUAESDSK`](https://explorer.solana.com/tx/4a6LZFT1CzBSpCGY6SUcw1MPwxKVXt7h2Z4J21MSrH5uKmXnNmXQtMzpJt4oPTKbjXDGzpZyHrAUMxsHkUAESDSK)
- anchor verify command:
  ```
  git checkout 776b1b7 &&\
  anchor verify  --provider.cluster mainnet -p validator_bonds \
    --env "GIT_REV=`git rev-parse --short HEAD`" --env 'GIT_REV_NAME=v1.3.0' vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4
  ```

## TS CLI&SDK [1.1.12](https://github.com/marinade-finance/validator-bonds/compare/v1.1.11...v1.1.12) (2024-02-19)

### Features

- `show-bond` command accepts vote account address, not only the bond account address

## TS CLI&SDK [1.1.11](https://github.com/marinade-finance/validator-bonds/compare/v1.1.10...v1.1.11) (2024-02-15)

### Fixes

- moved to work with contract update v1.2.0

### Features

- `show-bond` command is capable to list more bond records than before (still limited by `getProgramAccounts` RPC call)

## contract release v1.2.0 (2024-02-15)

- address: [`vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4`](https://explorer.solana.com/address/vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4)
- tag: [`contract-v1.2.0`](https://github.com/marinade-finance/validator-bonds/releases/tag/contract-v1.2.0), commit: [`7be11c7`](https://github.com/marinade-finance/validator-bonds/commit/7be11c7),
- tx: [`2D4JnDLZ7wuD41gzdMNYGc9Rya9AFR6XTZqhDxQGPq3bLY7WazadLHpH8AjFnZ6HtF6T4jLpGoqEd574Ecjb73hY`](https://explorer.solana.com/tx/2D4JnDLZ7wuD41gzdMNYGc9Rya9AFR6XTZqhDxQGPq3bLY7WazadLHpH8AjFnZ6HtF6T4jLpGoqEd574Ecjb73hY)
- anchor verify command:
  ```
  git checkout 7be11c7 &&\
  anchor verify  --provider.cluster mainnet -p validator_bonds \
    --env "GIT_REV=`git rev-parse --short HEAD`" --env 'GIT_REV_NAME=v1.2.0' vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4
  ```

## TS CLI&SDK [1.1.10](https://github.com/marinade-finance/validator-bonds/compare/v1.1.8...v1.1.10) (2024-02-04)

### Features

- allow init-bond to be used without validator identity signature, aligning with contract v1.1.0 update

## contract release v1.1.0 (2024-02-04)

- address: [`vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4`](https://explorer.solana.com/address/vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4)
- tag: [`284f060`](https://github.com/marinade-finance/validator-bonds/commit/284f060)
- tx: [`4o894JcxJJQcq9HXnfdrBKfydvgfxdXqgnbvGPK6vEoZeGXfeURunFBvhKEtBr7zrCjN5LYXrxXkvKSsdzUHTD1n`](https://explorer.solana.com/tx/4o894JcxJJQcq9HXnfdrBKfydvgfxdXqgnbvGPK6vEoZeGXfeURunFBvhKEtBr7zrCjN5LYXrxXkvKSsdzUHTD1n)
- anchor verify command:
  ```
  git checkout 284f060 &&\
  anchor verify  --provider.cluster mainnet -p validator_bonds --env "GIT_REV=`git rev-parse --short HEAD`" --env 'GIT_REV_NAME=v1.1.0'`
  ```

## TS CLI&SDK [1.1.8](https://github.com/marinade-finance/validator-bonds/compare/v1.1.7...v1.1.8) (2024-01-30)

### Fixes

- pubkeys arguments to accept keypair or wallet and take the pubkey part from it

## TS CLI&SDK [1.1.7](https://github.com/marinade-finance/validator-bonds/compare/v1.1.4...v1.1.7) (2024-01-27)

### Fixes

- CLI works better on confirming sent transactions

## TS CLI&SDK [1.1.4](https://github.com/marinade-finance/validator-bonds/compare/v1.1.3...v1.1.4) (2024-01-15)

### Fixes

- CLI does not require `--keypair` path to exist when `show-*` command or `--print-only` is used

## TS CLI&SDK [1.1.3](https://github.com/marinade-finance/validator-bonds/compare/v1.1.1...v1.1.3) (2024-01-12)

### Features

- adding create, cancel, withdraw request SDK functions

## validator-bonds contract release (2024-01-12)

- address: [`vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4`](https://explorer.solana.com/address/vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4)
- tag: [`16aec25`](https://github.com/marinade-finance/validator-bonds/commit/16aec2510a1d199c5d48458d77e09e45908a5944)
- tx: [`5WseNRgBgqQD2eZD6z4S8aFhPUWX741tiYGTnheENZ34SisH2rZVzsBotnVj52oTBxwCr5wSYqxog8FLMeXGrg58`](https://explorer.solana.com/tx/5WseNRgBgqQD2eZD6z4S8aFhPUWX741tiYGTnheENZ34SisH2rZVzsBotnVj52oTBxwCr5wSYqxog8FLMeXGrg58)

## TS CLI&SDK [1.1.1](https://github.com/marinade-finance/validator-bonds/compare/v1.1.0...v1.1.1) (2024-01-05)

### Features

- support for ledger in CLI
- adding fund bond CLI command

## validator-bonds contract release (2024-01-03)

- address: [`vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4`](https://explorer.solana.com/address/vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4)
- tag: [`33a5004`](https://github.com/marinade-finance/validator-bonds/commit/597ef8c9edac9c1ac02c533be7cbae937fceed1a)
- tx: [`5uSwyCpQe3zniVRU6sdbWdaoiLNoiAf9TggqhNRe7BsUN2hxquwWhERTd2jBcMVScmAgYNgA9keVxJ1qf6hnwJvf`](https://explorer.solana.com/tx/5uSwyCpQe3zniVRU6sdbWdaoiLNoiAf9TggqhNRe7BsUN2hxquwWhERTd2jBcMVScmAgYNgA9keVxJ1qf6hnwJvf)

## TS CLI&SDK [1.1.0](https://github.com/marinade-finance/validator-bonds/compare/cli_v1.0.3...v1.1.0) (2024-01-03)

### Features

- bond will be now created with validator identity signature instead of vote account withdrawer

### Fixes

- readme published to npm registry
- CLI fixing nodejs bin installation
- fixing `--keypair` argument being parsed correctly

## TS CLI&SDK [1.0.3](https://github.com/marinade-finance/validator-bonds/compare/v1.0.0...cli_v1.0.3) (2024-01-02)

### Fixes

- readme published to npm registry
- CLI fixing nodejs bin installation
- fixing `--keypair` argument being parsed correctly

## TS CLI&SDK [1.0.0](https://github.com/marinade-finance/validator-bonds/compare/v1.0.0) (2023-12-31)

### Features

- SDK and CLI with init, configure and show `Config` and `Bond` accounts
