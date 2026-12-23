# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Repository Overview

Solana monorepo for **Validator Bonds** — an on-chain protocol where validators post bonds as collateral for Marinade stake. Settlements distribute SOL to stakers affected by protected events (PSR) or validator bidding.

Program ID: `vBoNdEvzMrSai7is21XgVYik65mqtaKXuSdMBJ1xkW4`

Key data flow: snapshot → bid-distribution CLI → settlement JSON → merkle trees → on-chain settlements → claims.

## Build & Test

```sh
# Rust (all workspace crates)
cargo build                          # debug build (default)
cargo build --release --bin bid-distribution-cli

# TypeScript (SDK, CLI, packages)
pnpm install
pnpm build                           # anchor:build + all packages

# Linting
cargo fmt -- --check && cargo clippy --release   # or: pnpm lint:cargo
eslint . && prettier --check .                   # or: pnpm lint:ts
pnpm check                           # both

# Auto-fix
pnpm fix                             # prettier + eslint + cargo fmt + clippy --fix

# Tests
cargo test --features no-entrypoint -- --nocapture    # unit (fast)
pnpm test:unit                       # TS unit tests (sanity-check, cli-core, bonds-eventing)
pnpm test:litesvm                    # LiteSVM JS tests on the pinned mainnet stake program and feature set, rent is LiteSVM's default (builds anchor first)
pnpm test:validator                  # solana-test-validator suites, fresh validator per spec file (slow; scripts/test-validator.sh)
FILE=path/to/test.spec.ts pnpm test:validator   # single test-validator file

# Run a single LiteSVM test file
FILE=path/to/test.spec.ts pnpm test:litesvm

# Pinned mainnet stake program + feature set (fixtures/mainnet/): exits 1 on drift, refresh with `pnpm fixture:mainnet`
RPC_URL=<mainnet rpc> pnpm check:mainnet-fixture

# After on-chain program changes — sync IDL to SDK and resources
pnpm copy:idl

# Refresh institutional distribution test fixtures from private repo
pnpm test:download-institutional

# Run CLI from source
pnpm cli --help
pnpm cli:institutional --help
pnpm cli:check --help

# Publishing (requires MIXPANEL_TOKEN env var for CLI packages)
MIXPANEL_TOKEN=<token> pnpm publish:cli
pnpm publish:sdk
```

Rust toolchain: `1.97.1` (see `rust-toolchain.toml`). Anchor: `1.2.1`, Solana: `4.3.2` (see `Anchor.toml`). Node ≥ 24 required for the workspace (bonds-eventing loads the ESM-only slonik through `require`, and `.npmrc` sets `engine-strict`); the published CLIs still declare ≥ 20.18.0. Test builds stay SBPF v0 (`ANCHOR_BUILD_SBF_ARCH=v0`, for LiteSVM and Trident); the release builds v3 (`.github/program-buffer.toml`), the only arch mainnet deploys since SIMD-0500, and the snapshot-parser crate builds rocksdb, so clang/libclang must be installed.

**Footgun:** consumer TS packages (e.g. `bonds-eventing`) fail `eslint` with cryptic `"Unsafe … of a value of type error"` diagnostics until the workspace SDK is built, because typescript-eslint falls back to `error` for unresolved `@marinade.finance/validator-bonds-sdk` imports. Run `pnpm --filter @marinade.finance/validator-bonds-sdk build` (or `pnpm -r build`) before `pnpm check` on a fresh checkout.

## Simulation & Regression

```sh
# Regression test against production GCS data (caches inputs in ./regression-data)
./scripts/regression-test-settlements.sh --start-epoch 918 --end-epoch 918 --data-dir ./regression-data

# Fee simulation: runs bid-distribution-cli at multiple fee tiers; -t writes <tag>.yml AND renders <tag>.png
bun scripts/simulate-fee.ts -t <tag> <epoch|start-end> [max_fee_bps]...
# Render a chart standalone (simulate-fee -t already does this)
bun scripts/report-chart.ts <tag>.yml
```

Scripts in `scripts/` use `#!/usr/bin/env bun` (not `pnpm ts-node`). Exception: `scripts/mainnet-fixture.ts` runs on Node (`pnpm fixture:mainnet`, `pnpm check:mainnet-fixture`) so the LiteSVM fixture needs no Bun.

`pnpm test:validator` does not use `anchor test`: suites leave stake on vote accounts of validators that never run, which get leader slots and stall a shared validator (32-slot epochs) or fail `getAnchorValidatorInfo`. `scripts/test-validator.sh` starts a fresh `solana-test-validator` per spec file from `Test.toml` and keeps the ledger at `.anchor/test-ledger` (tests read the validator identity there).

## Architecture

### Rust workspace members

| Crate                                                 | Purpose                                                         |
| ----------------------------------------------------- | --------------------------------------------------------------- |
| `programs/validator-bonds`                            | Anchor on-chain program (the contract)                          |
| `common-rs`                                           | Shared Rust types: bond DTOs, settlement, config                |
| `merkle-tree`                                         | Generic Merkle tree library                                     |
| `bonds-collector`                                     | CLI: loads on-chain bond data → YAML                            |
| `api`                                                 | Axum HTTP server (OpenAPI) serving bonds data from Postgres     |
| `settlement-pipelines`                                | Pipeline CLIs: init/fund/claim/close settlements on-chain       |
| `settlement-distributions/bid-distribution`           | Core engine: SAM scores + rewards → bidding/PSR settlement JSON |
| `settlement-distributions/institutional-distribution` | Settlement engine for institutional staking payouts             |
| `settlement-distributions/merkle-generator`           | Generates Merkle tree JSON from settlement collections          |
| `settlement-distributions/settlement-common`          | Shared types: `SettlementCollection`, `StakeMetaIndex`          |

### On-chain program (`programs/validator-bonds/`)

Anchor program: 6 state accounts, 25 active instructions (`claim_settlement_v1` in `lib.rs` compiles only under `idl-build`, so the IDL keeps the `SettlementClaim` type).

- **States:** Config, Bond (PDA: config+vote_account), BondProduct (PDA: bond+product_type), Settlement (PDA: bond+merkle_root+epoch), SettlementClaims (bitmap dedup), WithdrawRequest (PDA: bond, one per bond).
- **Instructions:** config/ (init, configure, emergency pause/resume), bond/ (init, configure, configure_with_mint, mint, fund, fund_self_owned, refund_bond_balance), bond_product/ (init, configure), settlement/ (init, fund, close_v2, cancel, claim_v2, upsize_claims), withdraw/ (init, cancel, claim), stake/ (merge, reset, withdraw).
- **Access control:** admin_authority (config), operator_authority (settlements/funding), pause_authority (emergency), bond authority or validator identity (bond mgmt), permissionless (claims via merkle proof — mSOL-withdrawer leaves only into liquid stake-list members, closing expired settlements).
- **PDA seeds:** Bond: `b"bond_account"` + config + vote_account | Settlement: `b"settlement_account"` + bond + merkle_root + epoch_le_bytes | Bonds Withdrawer Authority: `b"bonds_authority"` + config | WithdrawRequest: `b"withdraw_account"` + bond

### TypeScript packages (`packages/`)

| Package                             | Purpose                                      |
| ----------------------------------- | -------------------------------------------- |
| `validator-bonds-sdk`               | Anchor-generated SDK + instruction builders  |
| `validator-bonds-cli`               | Public-facing CLI (`pnpm cli`)               |
| `validator-bonds-cli-institutional` | Institutional CLI                            |
| `validator-bonds-cli-core`          | Shared CLI utilities, notifications, banners |
| `validator-bonds-sanity-check`      | Settlement sanity verification CLI           |
| `bonds-eventing`                    | Stores bond events; `send` delivers them     |
| `validator-bonds-codama`            | Codama-generated client                      |

### bid-distribution engine (`settlement-distributions/bid-distribution/src/`)

The core off-chain computation. Inputs: SAM scores JSON, stakes snapshot JSON, rewards JSON files. Output: settlement collection + Merkle tree collection JSONs.

- `generators/bidding.rs` — computes bidding settlement claims from SAM auction results
- `generators/psr_events.rs` — computes PSR (Protected Staker Rate) event claims
- `generators/sam_penalties.rs` — bid-too-low and blacklist penalty claims
- `settlement_config.rs` — **do not modify** (fee config and settlement type mapping loaded from `settlement-config.yaml`)
- `rewards.rs` — parses inflation/MEV/block rewards input files
- `sam_meta.rs` — parses SAM scoring JSON
- `apy_api.rs` — fetches SSI/SSR PMPE from `apy.marinade.finance`

### Settlement pipelines (`settlement-pipelines/`)

Each binary handles one stage of the on-chain settlement lifecycle:

| Binary                 | Purpose                                      | Access         |
| ---------------------- | -------------------------------------------- | -------------- |
| `init-settlement`      | Create Settlement accounts from merkle trees | operator       |
| `fund-settlement`      | Fund from bond stake accounts                | operator       |
| `claim-settlement`     | Claim via merkle proofs (mSOL: stake list)   | permissionless |
| `close-settlement`     | Close expired, reset/withdraw stakes         | permissionless |
| `verify-settlement`    | Sanity check on-chain vs JSON                | read-only      |
| `merge-stakes`         | Consolidate stake accounts per validator     | permissionless |
| `list-settlement`      | Merkle tree JSON -> settlement listing       | offline        |
| `list-claimable-epoch` | Query claimable epochs                       | read-only      |

Exit code 100 = retriable failure (Buildkite retries up to 5x).

### Pipeline automation (`.buildkite/`)

Each YAML pipeline corresponds to a stage in the epoch settlement cycle:
`scheduler-bidding.yml` → `prepare-bid-distribution.yml` → `init-settlements.yml` → `fund-settlements.yml` → `claim-settlements.yml` → `close-settlements.yml`

Data is staged in GCS bucket `marinade-validator-bonds-mainnet/<epoch>/`.

`collect-bonds.yml` (every 30 min per bond type) stores bond event state in a hard-failing step and sends the pending events in a separate step that soft-fails only on exit 99, so a notifications outage never blocks the data the bonds API serves.

### Configuration

`settlement-config.yaml` at repo root configures the bid-distribution CLI (fee parameters, whitelist authorities, settlement types). This is the production config — simulation overrides use separate flags or env vars.

| Source          | Location                                                     |
| --------------- | ------------------------------------------------------------ |
| GCS bonds       | `gs://marinade-validator-bonds-mainnet/{epoch}/`             |
| GCS ETL         | `gs://marinade-stakes-etl-mainnet/{epoch}/`                  |
| Scoring API     | `https://scoring.marinade.finance/api/v1/scores/sam?epoch=N` |
| ds-sam-pipeline | GitHub `marinade-finance/ds-sam-pipeline`                    |
| Bonds API       | `https://validator-bonds-api.marinade.finance`               |

### Deployment runbooks (`runbooks/`)

Surfpool-based deployment scripts for on-chain program upgrades. See `runbooks/README.md` for setup; `txtx.yml` at repo root is the Surfpool config.

## Key Constraints

- `settlement-distributions/bid-distribution/src/settlement_config.rs` is **read-only** — never modify it.
- Never modify `.buildkite/` pipelines without understanding the full epoch flow.
- The **Facts** section below records settlement policy decisions — read it before touching settlement logic.
- `DEV_GUIDE.md` covers ops procedures: CLI broadcast banners (via marinade-notifications API) and CLI telemetry (Mixpanel via mix-proxy).
- Epochs ≥928 use unified pipeline output (`bid-distribution-settlements.json` + `unified-merkle-trees.json`); epochs ≤927 have separate SAM/PSR files. The regression script detects the format automatically.
- Settlement JSON written before the `funder`/`kind` schema change is intentionally not readable by current binaries — regenerating merkle trees for those epochs needs a pre-change build.
- `common-rs` stays free of `utoipa`, and API-presentation concerns (descriptions, deprecations) stay out of shared settlement crates. `api/src/dto.rs` therefore mirrors `ValidatorBondRecord` and `SettlementMeta` by hand on purpose; drift is guarded by the tests in that file, not by the compiler. Correcting an **existing** `ToSchema` derive with `#[schema(value_type = …)]` so the docs match what serde emits is fine — adding the dependency or consumer-facing prose is not.

## Facts

### VAT-unadmitted PSR policy

A `VatUnadmitted` event (SIMD-0357) pays stakers the full expected inflation EPR, `validator_rewards / Σstake × (1 − applied_bps/10000)`, not scaled by the validator's own uptime, and it replaces that validator's `DowntimeRevenueImpact` event. PSR makes stakers whole to the expected rate: an admitted validator at 50% uptime leaves its stakers at about the full rate (half on-chain, half from the downtime event), while a refused one pays nothing on-chain, so the bond covers the full rate. Scaling by uptime would leave stakers of a refused validator worse off than those of a slow one.

A refusal at the N→N+1 boundary also leaves the validator outside the Alpenglow committee of N+2: it is staked (`stake > 0`) with a null `epoch_stake`, so it earns nothing, and `DowntimeRevenueImpact` charges it at uptime 0 (`expected_credits: 0`, the full `actual_non_bid_pmpe`), with no check of the ETL folder of N. Agave freezes `epoch_stakes(N)` from the stake of N−1, so the charge needs stake in N−1 (`--past-validator-meta-collection`, `past-validators.json`, required in Alpenglow epochs): a validator first staked in N was never seated and is not charged.

Accepted gaps: VAT covers inflation only, so a refused validator's MEV/block shortfall in epoch N (part of `actual_non_bid_pmpe`) is not compensated; VAT prices from the chain, downtime from the ds-sam PMPE.

Gate, shared with institutional-staking `collectVatUnadmitted`: the admission-ticket feature is active, the epoch is an Alpenglow epoch past the migration (Agave burns the VAT only under Alpenglow, so Tower refusals since epoch 1006 have no debit and are not charged), the validator is absent from the stakes-etl `VATDebit` list of the epoch (`--vat-debits`, `rewards_validators_inflation_vat.json`), and its stakers got no inflation. An empty debit list fails the run. So does a non-debited voting validator whose stakers were paid, when it holds stake the run's PSR settlements pay (whitelisted stake authority, active delegation); any other such validator only warns. The snapshot's `inflation_rewards_admitted` is not read: it is null for balance and cutoff refusals. Missing stakers' inflation rows alone never charge a bond.

### Agave first-leader-window skip

In epochs 1065–1072 (`FIRST_LEADER_WINDOW_SKIP_EPOCHS`) Agave skips each validator's first leader window of the epoch (agave#16302), and Alpenglow pays the leader half of a slot's reward into the leader's credits. Expected Alpenglow credits therefore drop that window, `n − min(4, n)` per vote account with the same slots removed from N, while actual credits stay as paid; institutional-staking and ds-sam apply the same correction. A validator that produced its first window lands above 1 uptime, which is never charged. Accepted gap: the credits of a produced first window stay in the pooled Σcredits and raise every other validator's expected credits, at worst 36 bps in epoch 1065.

### Fundable amount

`fund_settlement` never moves a bond stake account's floor, `rent_exempt_reserve + minimum_stake_lamports` (1.00228288 SOL on mainnet), so `fundable_amount` sums each free bond-staked account above it: settlement stake is excluded and the withdraw request is not subtracted. It is neither a lower nor an upper bound of what funding pays: the fund pipeline merges same-state accounts first (one floor for the merged account), and a settlement split from a larger account keeps one more floor in its settlement stake account, which returns to the bond at close (`reset_stake`) and rejoins it at the next merge. Alerts accept that temporary gap rather than reserve a floor per settlement. A top-up lands in a new stake account, so it adds its amount minus one floor until merged. Select (institutional) bond alerts (bonds-eventing `institutional`, institutional-staking `check-bonds`) measure `effective_amount` against `max(stake / 2000, MIN_BOND_BALANCE_SOL)` and show `fundable_amount` for information only: multiplying the floors locked in open settlements by 2000 flagged validators that paid every settlement, while about 4 open settlements of ~1 SOL each are what a small stake cannot cover on stake/2000 alone. The minimum is 6 SOL, set in `collect-bonds.yml`, institutional-staking `check-bonds.yml` and select-dashboard `MIN_BOND_BALANCE_SOL`, kept in step by hand. SAM bidding alerts still stay clear only when both the balance and `fundable_amount` reach the required level; ds-sam stake decisions keep `effective_amount`.

### mSOL claim destination

A leaf whose withdrawer is the liquid withdraw PDA `9eG63CdHjsfhHmobHgLtESGC8GabbmRcaSpHAZrtmhco` can be claimed only into a stake account listed in the Marinade liquid stake list, because the liquid program ignores stake accounts outside its list and the SOL would be stranded. The program reads the list raw (State offsets 150/182/186, `staker__` discriminator, live records below `count`) from the two optional accounts after `stake_program`. `claim_settlement_v2` keeps its name, args and account positions 0–5 byte-identical: stakes-etl (`claims.rs`) decodes args by offset from the end and staking-rewards (`processor.rs`) by strict borsh, both reading accounts 4/5 by position. Other program-owned withdrawers are out of scope (README Known constraints).
