#!/bin/bash

# Markdown digest of how settlements changed from epoch N-1 to N, for a person or an LLM to judge

set -eo pipefail

TOP=15
RPC_URL_ARG=""
while [[ "$#" -gt 0 ]]; do
  case $1 in
    --epoch) EPOCH="$2"; shift ;;
    --settlements-files) SETTLEMENTS_FILES_ARG="$2"; shift ;;
    --config-files) CONFIG_FILES_ARG="$2"; shift ;;
    --bonds-config) BONDS_CONFIG="$2"; shift ;;
    --rpc-url) RPC_URL_ARG="$2"; shift ;;
    --gs-bucket) GS_BUCKET="$2"; shift ;;
    --institutional-bucket) INSTITUTIONAL_BUCKET="$2"; shift ;;
    --scoring-api-url) SCORING_API_URL="$2"; shift ;;
    --top) TOP="$2"; shift ;;
    *) echo "Unknown parameter passed: $1" >&2; exit 1 ;;
  esac
  shift
done

if [[ -z "$EPOCH" || -z "$SETTLEMENTS_FILES_ARG" || -z "$BONDS_CONFIG" || -z "$GS_BUCKET" ]]; then
  echo "Usage: $0 --epoch <N> --settlements-files <a.json,b.json> --bonds-config <pubkey> --gs-bucket <gs://...>" \
    "[--config-files <c.yaml,...>] [--rpc-url <url>] [--top <count>] [--institutional-bucket <gs://...>]" \
    "[--scoring-api-url <https://.../api/v1>]" >&2
  exit 1
fi

JQ_LIB='def sol: . / 1e9 * 1000 | round / 1000; def amount: sub(" SOLs?$"; "") | tonumber | if . < 0 then 0 else . end;
  def row: "| " + join(" | ") + " |";'

PREV_EPOCH=$((EPOCH - 1))
WORK_DIR=$(mktemp -d)
trap 'rm -rf "$WORK_DIR"' EXIT
IFS=',' read -ra SETTLEMENTS_FILES <<< "$SETTLEMENTS_FILES_ARG"
IFS=',' read -ra CONFIG_FILES <<< "${CONFIG_FILES_ARG:-}"

for e in "$PREV_EPOCH" "$EPOCH"; do
  mkdir -p "$WORK_DIR/$e"
  : > "$WORK_DIR/$e/rows.jsonl"
  for f in "${SETTLEMENTS_FILES[@]}"; do
    if gcloud storage cp -q "$GS_BUCKET/$e/$f" "$WORK_DIR/$e/$f" 2>/dev/null; then
      # one row per settlement; a ProtectedEvent reason is an object keyed by its event kind
      jq -c --arg file "$f" '.settlements[] | {
        file: $file,
        vote: .vote_account,
        reason: (.reason | if type == "string" then . else (keys[0] + "/" + (.[keys[0]] | keys[0])) end),
        funder,
        lamports: .claims_amount,
        claims: .claims_count,
        marinade_stake: (.details.total_marinade_active_stake? // null),
        effective_bid: (.details.auction_effective_static_bid? // null),
        stakers_claim: (.details.stakers_total_claim? // null),
        marinade_fee: (.details.marinade_fee_claim? // null),
        dao_fee: (.details.dao_fee_claim? // null),
        staker_lamports: ([.claims[] | select(.kind == "StakerPayout") | .claim_amount] | add // 0),
        fee_lamports: ([.claims[] | select(.kind == "FeeDeposit") | .claim_amount] | add // 0)
      }' "$WORK_DIR/$e/$f" >> "$WORK_DIR/$e/rows.jsonl"
    else
      echo "> WARNING: '$f' is missing for epoch $e" >> "$WORK_DIR/missing.md"
    fi
  done
  jq -s '.' "$WORK_DIR/$e/rows.jsonl" > "$WORK_DIR/$e/rows.json"
done

echo "#### Settlements context: epoch $EPOCH compared to epoch $PREV_EPOCH"
echo
echo "Amounts in SOL. Settlement files: ${SETTLEMENTS_FILES[*]}"
[[ -f "$WORK_DIR/missing.md" ]] && cat "$WORK_DIR/missing.md"
echo

echo "##### Totals per source file, reason and funder"
echo
jq -r -n --slurpfile prev "$WORK_DIR/$PREV_EPOCH/rows.json" --slurpfile cur "$WORK_DIR/$EPOCH/rows.json" "$JQ_LIB"'
  def totals: group_by([.file, .reason, .funder]) | map({key: ([.[0].file, .[0].reason, .[0].funder] | join(" | ")),
    value: {n: length, claims: (map(.claims) | add), lamports: (map(.lamports) | add)}}) | from_entries;
  ($prev[0] | totals) as $p | ($cur[0] | totals) as $c
  | "| file | reason | funder | settlements prev → now | claims prev → now | SOL prev → now | change |",
    "|---|---|---|---|---|---|---|",
    (($p + $c) | keys[] as $k
      | ($p[$k] // {n: 0, claims: 0, lamports: 0}) as $a | ($c[$k] // {n: 0, claims: 0, lamports: 0}) as $b
      | "| \($k) | \($a.n) → \($b.n) | \($a.claims) → \($b.claims) | \($a.lamports | sol) → \($b.lamports | sol) | "
        + (if $a.lamports == 0 then "new" else "\(($b.lamports - $a.lamports) / $a.lamports * 100 | round)%" end) + " |")
'
echo

echo "##### Bidding split (where the bid revenue goes)"
echo
jq -r -n --slurpfile prev "$WORK_DIR/$PREV_EPOCH/rows.json" --slurpfile cur "$WORK_DIR/$EPOCH/rows.json" "$JQ_LIB"'
  def split: map(select(.reason == "Bidding")) | {
    stakers: (map(.stakers_claim // 0) | add // 0), marinade_fee: (map(.marinade_fee // 0) | add // 0),
    dao_fee: (map(.dao_fee // 0) | add // 0), marinade_stake: (map(.marinade_stake // 0) | add // 0),
    max_effective_bid: (map(.effective_bid // "0" | tonumber) | max // 0)};
  ($prev[0] | split) as $a | ($cur[0] | split) as $b
  | if ($a.stakers + $a.marinade_fee + $a.dao_fee + $b.stakers + $b.marinade_fee + $b.dao_fee) == 0 then "No Bidding settlements."
    else "| metric | prev | now |", "|---|---|---|",
      "| stakers claims SOL | \($a.stakers | sol) | \($b.stakers | sol) |",
      "| marinade fee SOL | \($a.marinade_fee | sol) | \($b.marinade_fee | sol) |",
      "| dao fee SOL | \($a.dao_fee | sol) | \($b.dao_fee | sol) |",
      "| marinade active stake SOL | \($a.marinade_stake | sol) | \($b.marinade_stake | sol) |",
      "| max effective static bid (PMPE) | \($a.max_effective_bid) | \($b.max_effective_bid) |"
    end
'
echo

BONDS_JSON="$WORK_DIR/bonds.json"
echo '[]' > "$BONDS_JSON"
if [[ -n "$RPC_URL_ARG" ]]; then
  SCRIPT_DIR=$(dirname "${BASH_SOURCE[0]}")
  if ! pnpm --dir "$SCRIPT_DIR/.." --silent cli -u "$RPC_URL_ARG" show-bond --config "$BONDS_CONFIG" --with-funding -f json > "$BONDS_JSON" \
    || ! jq -e 'type == "array"' "$BONDS_JSON" > /dev/null 2>&1; then
    echo '[]' > "$BONDS_JSON"
    echo "> WARNING: on-chain bond funding could not be loaded"
    echo
  fi
else
  echo "> WARNING: no RPC URL, on-chain bond funding not loaded"
  echo
fi

# traces a bid move to the validators that entered or left the winning set
if [[ -n "$SCORING_API_URL" ]]; then
  echo "##### SAM auction prev → now"
  echo
  if curl -sfL --max-time 60 "$SCORING_API_URL/scores/sam?epoch=$PREV_EPOCH" -o "$WORK_DIR/sam-prev.json" \
    && curl -sfL --max-time 60 "$SCORING_API_URL/scores/sam?epoch=$EPOCH" -o "$WORK_DIR/sam-cur.json" \
    && jq -e -s 'all(.[]; type == "array" and length > 0)' "$WORK_DIR/sam-prev.json" "$WORK_DIR/sam-cur.json" > /dev/null 2>&1; then
    echo "Auction results of the scoring API for both epochs; the bids are PMPE, 'won' is the Marinade SAM stake target."
    echo
    jq -r -n --argjson top "$TOP" --slurpfile prev "$WORK_DIR/sam-prev.json" --slurpfile cur "$WORK_DIR/sam-cur.json" \
      --slurpfile bonds "$BONDS_JSON" "$JQ_LIB"'
      def r4: . * 10000 | round / 10000;
      def median: sort | if length == 0 then 0 else (.[(length - 1) / 2 | floor] + .[length / 2 | floor]) / 2 end;
      def per_vote: map({key: .voteAccount, value: {target: (.marinadeSamTargetSol // 0),
        bid: (.revShare.bidPmpe // 0), total: (.revShare.totalPmpe // 0),
        eff: (.revShare.auctionEffectiveStaticBidPmpe // 0), bond: (.values.bondBalanceSol // 0),
        risk: (.values.bondRiskFeeSol // 0)}}) | from_entries;
      def summary: [.[] | select(.target > 0)] as $won | {
        winners: ($won | length), min_total: ($won | map(.total) | min // 0),
        max_eff: ($won | map(.eff) | max // 0), median_eff: ($won | map(.eff) | median),
        bid_sol: ($won | map(.target * .eff / 1000) | add // 0), risk_sol: (map(.risk) | add // 0)};
      ($prev[0] | per_vote) as $p | ($cur[0] | per_vote) as $c
      | ($p | summary) as $sp | ($c | summary) as $sc
      | ($bonds[0] | map({key: .account.voteAccount, value: (.withdrawRequest | if type == "object" then .account.epoch else null end)})
          | from_entries) as $wr
      | "| metric | prev | now |", "|---|---|---|",
        "| SAM TVL SOL | \($prev[0][0].metadata.tvl.marinadeSamTvlSol // 0 | round) | \($cur[0][0].metadata.tvl.marinadeSamTvlSol // 0 | round) |",
        "| winning validators | \($sp.winners) | \($sc.winners) |",
        "| lowest winning total PMPE (clearing price) | \($sp.min_total | r4) | \($sc.min_total | r4) |",
        "| max / median effective static bid PMPE | \($sp.max_eff | r4) / \($sp.median_eff | r4) | \($sc.max_eff | r4) / \($sc.median_eff | r4) |",
        "| bid revenue SOL, estimated from targets | \($sp.bid_sol * 1000 | round / 1000) | \($sc.bid_sol * 1000 | round / 1000) |",
        "| bond risk fee SOL | \($sp.risk_sol * 1000 | round / 1000) | \($sc.risk_sol * 1000 | round / 1000) |",
        "",
        "Top \($top) validators by change of the won stake; a validator whose bond balance fell to 0 leaves the winning set:",
        "",
        "| vote account | won SOL prev → now | bid PMPE prev → now | total PMPE prev → now | bond balance SOL prev → now | bond risk fee SOL now | withdraw request epoch |",
        "|---|---|---|---|---|---|---|",
        ([($p + $c) | keys[] | . as $v | {vote: $v, a: ($p[$v] // {target: 0}), c: ($c[$v] // {target: 0})}
          | . + {delta: ((.c.target - .a.target) | if . < 0 then -. else . end)} | select(.delta > 0)]
          | sort_by(-.delta) | .[:$top][]
          | [.vote, "\(.a.target | round) → \(.c.target | round)", "\(.a.bid // 0) → \(.c.bid // 0)",
             "\(.a.total // 0 | r4) → \(.c.total // 0 | r4)", "\(.a.bond // 0 | r4) → \(.c.bond // 0 | r4)",
             "\(.c.risk // 0 | r4)", "\($wr[.vote] // "-")"] | row)
    ' || echo "> WARNING: SAM auction section could not be computed from the scoring API results"
  else
    echo "> WARNING: SAM auction results are not available for both epochs from $SCORING_API_URL"
  fi
  echo
fi

echo "##### Top $TOP validators by change of claimed amount"
echo
echo "Bond columns are the on-chain state now; 'active' is the bond less the withdraw request (0 when the request covers it all)."
echo
jq -r -n --argjson top "$TOP" --slurpfile prev "$WORK_DIR/$PREV_EPOCH/rows.json" --slurpfile cur "$WORK_DIR/$EPOCH/rows.json" \
  --slurpfile bonds "$BONDS_JSON" "$JQ_LIB"'
  def per_vote: group_by(.vote) | map({key: .[0].vote, value: {lamports: (map(.lamports) | add),
    staker_lamports: (map(.staker_lamports) | add), fee_lamports: (map(.fee_lamports) | add),
    reasons: (map(.reason) | unique | join(",")), marinade_stake: (map(.marinade_stake // empty) | first // null),
    effective_bid: (map(.effective_bid // empty) | first // null)}}) | from_entries;
  ($prev[0] | per_vote) as $p | ($cur[0] | per_vote) as $c
  | ($bonds[0] | map({key: .account.voteAccount, value: .}) | from_entries) as $b
  | ($prev[0] + $cur[0] | any(.marinade_stake != null or .effective_bid != null)) as $bidding
  | [($p + $c) | keys[] | {vote: ., a: ($p[.] // {lamports: 0}), c: ($c[.] // {lamports: 0})}
      | . + {delta: (.c.lamports - .a.lamports)}] as $all
  | (["vote account", "reasons now", "SOL prev → now"]
      + (if $bidding then ["marinade stake SOL prev → now", "effective bid prev → now"]
         else ["staker claims SOL prev → now", "fee claims SOL prev → now"] end)
      + ["bond active SOL", "bond at settlements SOL", "bond to withdraw SOL"]
      + (if $bidding then ["bond bid (lamports per 1000 SOL)"] else [] end)) as $header
  | "Validators prev → now: \($p | length) → \($c | length); new: \([$all[] | select(.a.lamports == 0)] | length), dropped: \([$all[] | select(.c.lamports == 0)] | length)",
    "",
    ($header | row),
    "|" + ($header | map("---") | join("|")) + "|",
    ($all | sort_by(-(.delta | if . < 0 then -. else . end)) | .[:$top][]
      | ($b[.vote] // null) as $bond
      | ([.vote, (.c.reasons // "-"), "\(.a.lamports | sol) → \(.c.lamports | sol)"]
        + (if $bidding then ["\(.a.marinade_stake // 0 | sol) → \(.c.marinade_stake // 0 | sol)",
            "\(.a.effective_bid // "-") → \(.c.effective_bid // "-")"]
           else ["\(.a.staker_lamports // 0 | sol) → \(.c.staker_lamports // 0 | sol)",
            "\(.a.fee_lamports // 0 | sol) → \(.c.fee_lamports // 0 | sol)"] end)
        + (if $bond == null then ["no bond data", "-", "-"]
           else ["\($bond.amountActive | amount)", "\($bond.amountAtSettlements | amount)", "\($bond.amountToWithdraw | amount)"] end)
        + (if $bidding then [if $bond == null then "-" else $bond.account.costPerMillePerEpoch | sub(" lamports?$"; "") end]
           else [] end)
        | row))
'
echo

if [[ $(jq 'length' "$BONDS_JSON") -gt 0 ]]; then
  echo "##### Validators whose claim now exceeds the active bond amount"
  echo
  echo "Such a settlement is funded from what is fundable, an estimate: each split keeps one more ~1 SOL floor, merging"
  echo "accounts frees floors. A withdraw request does not stop funding until the validator claims it. 'withdraw claimable' is"
  echo "when the validator can take the bond out, so the settlements must be funded before then."
  echo
  jq -r -n --slurpfile cur "$WORK_DIR/$EPOCH/rows.json" --slurpfile bonds "$BONDS_JSON" "$JQ_LIB"'
    def lamports: amount * 1e9 | round;
    ($bonds[0] | map({key: .account.voteAccount, value: {active: (.amountActive // "0" | lamports),
      fundable: (.amountFundable // "0" | lamports), to_withdraw: (.amountToWithdraw // "0" | lamports),
      elapse: .epochsToElapseToWithdraw,
      request_epoch: (.withdrawRequest | if type == "object" then .account.epoch else null end)}})
      | from_entries) as $b
    | [$cur[0] | map(select(.funder == "ValidatorBond")) | group_by(.vote)[] | {vote: .[0].vote, claim: (map(.lamports) | add)}
        | . + ($b[.vote] // {active: 0, fundable: 0}) | select(.claim > .active)] | sort_by(-.claim) as $short
    | if ($short | length) == 0 then "None."
      else "| vote account | claim SOL | bond active SOL | bond fundable SOL | withdraw claimable |", "|---|---|---|---|---|",
        ($short[] | "| \(.vote) | \(.claim | sol) | \(.active / 1e9) | \(.fundable / 1e9) | "
          + (if (.request_epoch // null) == null then "no request"
             elif .fundable == 0 then "nothing left to fund (requested epoch \(.request_epoch))"
             elif .to_withdraw == 0 then "request already withdrawn (requested epoch \(.request_epoch))"
             elif .elapse == null then "⛔ now (requested epoch \(.request_epoch))"
             elif (.elapse | tonumber) <= 2 then "⚠️ in \(.elapse) epoch(s) (requested epoch \(.request_epoch))"
             else "in \(.elapse) epochs" end) + " |") end
  '
  echo
fi

# the inputs the institutional claims are computed from, so a claim change can be traced to its driver
if [[ -n "$INSTITUTIONAL_BUCKET" ]]; then
  echo "##### Institutional reward drivers"
  echo
  if gcloud storage cp -q "$INSTITUTIONAL_BUCKET/$PREV_EPOCH/institutional-payouts.json" "$WORK_DIR/payouts-prev.json" 2>/dev/null \
    && gcloud storage cp -q "$INSTITUTIONAL_BUCKET/$EPOCH/institutional-payouts.json" "$WORK_DIR/payouts-cur.json" 2>/dev/null; then
    echo "Rewards of the whole validator stake ('total stake'), prev → now; the payouts take the institutional stake share of them."
    echo "'kept by validator' is its commission plus block (priority) fees, less the Jito priority share paid to stakers;"
    echo "only it funds the payout claims, stakers' MEV and inflation raise the APY only."
    echo "Validators are the Select ones plus any other that is paid; 'Select' says which."
    echo
    jq -r -n --argjson top "$TOP" --slurpfile prev "$WORK_DIR/payouts-prev.json" --slurpfile cur "$WORK_DIR/payouts-cur.json" "$JQ_LIB"'
      def num: tonumber? // 0;
      def pct: if . == null then "-" else num * 10000 | round / 100 | tostring + "%" end;
      def ab($a; $b): "\($a) → \($b)";
      def side($r; f): if $r == null then "-" else $r | f end;
      def sum(f): map(f) | add // 0;
      def per_vote: (.validatorPayoutInfo | map({key: .voteAccount, value: .}) | from_entries) as $pay
        | [.validators[] | select(.isInstitutional or $pay[.voteAccount] != null)]
        | map(($pay[.voteAccount] // {}) as $o | {key: .voteAccount, value: {
          name: (.name // "-"), select: .isInstitutional, apy: (.apy | num), uptime: (.uptime | num),
          effective: (.stakedAmounts.totalEffective | num), stake: (.stakedAmounts.institutionalEffective | num),
          mev: (.stakersMevRewards | num), inflation: (.stakersInflationRewards | num),
          priority: (.validatorTotalPriorityRewards | num), kept: (.validatorRewards | num), total: (.totalRewards | num),
          staker: ($o.distributeToStakersLamports | num), distributor: ($o.distributorFeeLamports | num),
          psr: ($o.psrFeeLamports | num)}}) | from_entries;
      # same set and trim as trimmedMeanApy of institutional-staking anomalyDetector.ts
      def trimmed_apy: [.[] | select(.select and .effective > 0 and .apy > 0) | .apy] | sort | length as $n
        | (if $n < 3 then 0 else [1, ($n * 0.05 | floor)] | max end) as $t
        | .[$t:$n - $t] | if length == 0 then null else add / length end;
      def totals: [.[]] | {n: length, select: (map(select(.select)) | length), effective: sum(.effective), stake: sum(.stake),
        mev: sum(.mev), inflation: sum(.inflation), priority: sum(.priority), kept: sum(.kept), total: sum(.total),
        apy: trimmed_apy, psr: sum(.psr), staker: sum(.staker), distributor: sum(.distributor)};
      def sel: if .select then "yes" else "no" end;
      ($prev[0] | per_vote) as $p | ($cur[0] | per_vote) as $c
      | ($p | totals) as $tp | ($c | totals) as $tc
      | [($p + $c) | keys[] | {vote: ., a: ($p[.] // null), c: ($c[.] // null)}
        | . + {dpay: (((.c.staker // 0) + (.c.distributor // 0)) - ((.a.staker // 0) + (.a.distributor // 0))
                 | if . < 0 then -. else . end),
               dapy: (if .a == null or .c == null then 0 else .c.apy - .a.apy | if . < 0 then -. else . end end)}] as $all
      | "| total over \($tp.n) → \($tc.n) validators (Select \($tp.select) → \($tc.select)) | prev | now |", "|---|---|---|",
      "| total stake SOL | \($tp.effective | sol) | \($tc.effective | sol) |",
      "| institutional stake SOL | \($tp.stake | sol) | \($tc.stake | sol) |",
      "| stakers inflation SOL | \($tp.inflation | sol) | \($tc.inflation | sol) |",
      "| stakers MEV SOL | \($tp.mev | sol) | \($tc.mev | sol) |",
      "| block (priority) fees SOL | \($tp.priority | sol) | \($tc.priority | sol) |",
      "| kept by validator SOL | \($tp.kept | sol) | \($tc.kept | sol) |",
      "| total rewards SOL | \($tp.total | sol) | \($tc.total | sol) |",
      "| average APY (Select, 5% trimmed mean as the check) | \($tp.apy | pct) | \($tc.apy | pct) |",
      "| PSR percentile APY | \($prev[0].psrPercentileData.psrPercentileApy | pct) | \($cur[0].psrPercentileData.psrPercentileApy | pct) |",
      "| PSR fee SOL | \($tp.psr | sol) | \($tc.psr | sol) |",
      "| staker payout SOL | \($tp.staker | sol) | \($tc.staker | sol) |",
      "| distributor payout SOL | \($tp.distributor | sol) | \($tc.distributor | sol) |",
      "",
      "Validators prev → now: \($p | length) → \($c | length); new: \([$all[] | select(.a == null)] | length), dropped: \([$all[] | select(.c == null)] | length)",
      "",
      "Top \($top) validators by change of payout (staker + distributor), plus the 3 largest APY moves:",
      "",
      (([$all | sort_by(-.dpay) | .[:$top][] | .vote] + [$all | sort_by(-.dapy) | .[:3][] | .vote] | unique) as $picked
       | (["vote account", "name", "Select", "total stake SOL", "institutional stake SOL", "APY", "stakers MEV SOL", "block fees SOL",
           "kept by validator SOL", "uptime", "PSR fee SOL", "staker payout SOL", "distributor payout SOL"] | row),
         "|---|---|---|---|---|---|---|---|---|---|---|---|---|",
         ($all | map(select(.vote as $v | $picked | index($v))) | sort_by(-.dpay)[]
           | [.vote, ((.c // .a).name), ab(side(.a; sel); side(.c; sel)),
              ab(side(.a; .effective | sol); side(.c; .effective | sol)), ab(side(.a; .stake | sol); side(.c; .stake | sol)),
              ab(side(.a; .apy | pct); side(.c; .apy | pct)), ab(side(.a; .mev | sol); side(.c; .mev | sol)),
              ab(side(.a; .priority | sol); side(.c; .priority | sol)), ab(side(.a; .kept | sol); side(.c; .kept | sol)),
              ab(side(.a; .uptime * 10000 | round / 10000); side(.c; .uptime * 10000 | round / 10000)),
              ab(side(.a; .psr | sol); side(.c; .psr | sol)),
              ab(side(.a; .staker | sol); side(.c; .staker | sol)), ab(side(.a; .distributor | sol); side(.c; .distributor | sol))]
           | row))
    ' || echo "> WARNING: institutional reward drivers could not be computed from institutional-payouts.json"
  else
    echo "> WARNING: institutional-payouts.json is not available for both epochs in $INSTITUTIONAL_BUCKET"
  fi
  echo
fi

for f in "${CONFIG_FILES[@]}"; do
  echo "##### Config '$f' change from epoch $PREV_EPOCH"
  echo
  if gcloud storage cp -q "$GS_BUCKET/$PREV_EPOCH/$f" "$WORK_DIR/prev-$f" 2>/dev/null \
    && gcloud storage cp -q "$GS_BUCKET/$EPOCH/$f" "$WORK_DIR/cur-$f" 2>/dev/null; then
    if diff -u --label "epoch $PREV_EPOCH" --label "epoch $EPOCH" "$WORK_DIR/prev-$f" "$WORK_DIR/cur-$f" > "$WORK_DIR/config.diff"; then
      echo "Identical."
    else
      echo '```diff'
      cat "$WORK_DIR/config.diff"
      echo '```'
    fi
  else
    echo "Not available for both epochs."
  fi
  echo
done
