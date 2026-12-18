import VaporProofs.Ranking
import VaporProofs.Meter

/-!
# Vapor Lean 4 Differential Oracle CLI

Reads newline-delimited, tab-separated commands from `stdin` and prints one
tab-separated response per line to `stdout` so `vapor-core` property tests can
verify differential equivalence against the Lean 4 ranking and lease models.
-/

open VaporProofs

private def trimStr (s : String) : String :=
  s.trimAscii.toString

private def parseNat? (s : String) : Option Nat :=
  (trimStr s).toNat?

private def parseSeconds? (s : String) : Option Nat :=
  (parseNat? s).filter (· < 2 ^ 64)

private def parseBool? (s : String) : Option Bool :=
  match trimStr s with
  | "0" | "false" => some false
  | "1" | "true" => some true
  | _ => none

private def parseProvider? (s : String) : Option ProviderKind :=
  match trimStr s with
  | "claude" => some .Claude
  | "codex" => some .Codex
  | "agy" | "antigravity" => some .Antigravity
  | _ => none

private def formatProvider : ProviderKind → String
  | .Claude => "claude"
  | .Codex => "codex"
  | .Antigravity => "agy"

private def parseTier? (s : String) : Option ModelTier :=
  match trimStr s with
  | "frontier" => some .Frontier
  | "standard" => some .Standard
  | "hydrogen" => some .Hydrogen
  | _ => none

private def formatTier : ModelTier → String
  | .Frontier => "frontier"
  | .Standard => "standard"
  | .Hydrogen => "hydrogen"

private def formatLease (l : Lease) : String :=
  String.intercalate "\t"
    [ toString l.token, l.sessionId, l.hostId, l.accountId,
      formatProvider l.provider, formatTier l.tier,
      toString l.acquiredAtSecs, toString l.expiresAtSecs ]

private def formatBand : QuotaBand → String
  | .Spare => "Spare"
  | .Unknown => "Unknown"
  | .Even => "Even"
  | .Short => "Short"

private def formatBool (b : Bool) : String :=
  if b then "1" else "0"

private def parseOptStr (s : String) : Option String :=
  let t := trimStr s
  if t == "-" || t.isEmpty then none else some t

private def parseCsvList (s : String) : List String :=
  let t := trimStr s
  if t == "-" || t.isEmpty then
    []
  else
    (t.splitOn ",").filter (fun item => !item.isEmpty)

private def parseWindow? (s : String) : Except String (Option QuotaWindow) := do
  let t := trimStr s
  if t == "-" then
    return none
  match t.splitOn "," with
  | [usedStr, winStr, resetStr] =>
    let some usedNat := parseNat? usedStr | throw "BAD_WINDOW_USED"
    let some winSecs := parseSeconds? winStr | throw "BAD_WINDOW_SECS"
    if h : usedNat ≤ bpFull then
      let resetOpt ←
        if trimStr resetStr == "-" then
          pure none
        else
          match parseSeconds? resetStr with
          | some r => pure (some r)
          | none => throw "BAD_WINDOW_RESET"
      return some { used := ⟨usedNat, h⟩, resetsAtSecs := resetOpt, windowSecs := winSecs }
    else
      throw "BPS_OUT_OF_RANGE"
  | _ => throw "BAD_WINDOW_SPEC"

private def parsePairs : List String → Except String (List QuotaGroup)
  | [] => pure []
  | five :: week :: rest => do
    let pair := (← parseWindow? five, ← parseWindow? week)
    return pair :: (← parsePairs rest)
  | _ => throw "BAD_GROUP"

private def parseGroups (fields : List String) : Except String (List QuotaGroup) := do
  let count :: pairs := fields | return []
  let some n := parseNat? count | throw "BAD_GROUP_COUNT"
  if n * 2 != pairs.length then throw "BAD_GROUP_COUNT"
  parsePairs pairs

private def handleCommand (state : PoolState) (parts : List String) :
    Except String (PoolState × String) := do
  match parts with
  | ["RESET"] =>
    return (emptyPoolState, "OK\tRESET")
  | ["RANK_KEY", nowStr, activeStr, accountId, fiveStr, weekStr] =>
    let some nowSecs := parseNat? nowStr | throw "BAD_NOW"
    let some active := parseNat? activeStr | throw "BAD_ACTIVE"
    let five ← parseWindow? fiveStr
    let week ← parseWindow? weekStr
    let rk := computeRankKey five week nowSecs active accountId
    let out :=
      s!"OK\tRANK_KEY\t{formatBool rk.demoted}\t{formatBand rk.band}\t{rk.score}\t{rk.activeSessions}\t{rk.remainingBps}\t{rk.accountId}"
    return (state, out)
  | "UPSERT" :: id :: provStr :: readyStr :: pinnedStr :: imgStr :: obsStr ::
      fiveStr :: weekStr :: fields =>
    let some provider := parseProvider? provStr | throw "BAD_PROVIDER"
    let some ready := parseBool? readyStr | throw "BAD_READY"
    let some supportsImages := parseBool? imgStr | throw "BAD_IMAGES"
    let some observedAt := parseSeconds? obsStr | throw "BAD_OBSERVED"
    let five ← parseWindow? fiveStr
    let week ← parseWindow? weekStr
    let groups ← parseGroups fields
    let entry : AccountEntry :=
      { id := id
        provider := provider
        ready := ready
        pinnedHost := parseOptStr pinnedStr
        supportsImages := supportsImages
        observedAtSecs := observedAt
        fiveHour := five
        weekly := week
        groups := groups }
    let state' := upsertAccount state entry
    let act := activeSessions state' id
    let fr := activeFrontier state' id
    return (state', s!"OK\tUPSERT\t{act}\t{fr}")
  | ["METER", id] =>
    let some acc := state.accounts.find? (·.id == id) | throw "MISSING_ACCOUNT"
    return (state, s!"OK\tMETER\t{acc.groups.length}\t{acc.observedAtSecs}\t{meterEnd acc}")
  | ["METER_DIFF", left, right] =>
    let some a := state.accounts.find? (·.id == left) | throw "MISSING_ACCOUNT"
    let some b := state.accounts.find? (·.id == right) | throw "MISSING_ACCOUNT"
    let render := fun (t : Option Nat) => (t.map toString).getD "-"
    let blocked := firstMeterDifference (fun _ limited => limited) a b
    let deadline := firstMeterDifference meterDeadline a b
    return (state, s!"OK\tMETER_DIFF\t{render blocked}\t{render deadline}")
  | ["RANK_POOL", nowStr] =>
    let some nowSecs := parseNat? nowStr | throw "BAD_NOW"
    let ranked := rankAccounts state nowSecs
    let ids := String.intercalate "," (ranked.map AccountEntry.id)
    return (state, s!"OK\tRANK_POOL\t{ids}")
  | [ "ACQUIRE", nowStr, sessionId, hostId, provStr, tierStr, ttlStr
    , imgStr, exclStr, reqFbStr, reqCrossStr, polFbStr, polCrossStr, capStr ] =>
    let some nowSecs := parseNat? nowStr | throw "BAD_NOW"
    let some provider := parseProvider? provStr | throw "BAD_PROVIDER"
    let some tier := parseTier? tierStr | throw "BAD_TIER"
    let some ttlSecs := parseNat? ttlStr | throw "BAD_TTL"
    let some hasImages := parseBool? imgStr | throw "BAD_IMAGES"
    let some reqFb := parseBool? reqFbStr | throw "BAD_REQ_FB"
    let some reqCross := parseBool? reqCrossStr | throw "BAD_REQ_CROSS"
    let some polFb := parseBool? polFbStr | throw "BAD_POL_FB"
    let some polCross := parseBool? polCrossStr | throw "BAD_POL_CROSS"
    let some cap := parseNat? capStr | throw "BAD_CAP"
    let req : AcquireRequest :=
      { sessionId := sessionId
        hostId := hostId
        provider := provider
        tier := tier
        ttlSecs := ttlSecs
        hasQueuedImages := hasImages
        excludeAccounts := parseCsvList exclStr
        allowModelFallback := reqFb
        allowCrossProvider := reqCross }
    let policy : RoutingPolicy :=
      { allowModelFallback := polFb
        allowCrossProvider := polCross
        frontierSessionsPerAccount := cap }
    let (state', leaseOpt) := acquirePool state req nowSecs policy
    match leaseOpt with
    | none =>
      return (state', "OK\tNONE")
    | some l =>
      return (state', s!"OK\tLEASE\t{formatLease l}")
  | ["LEASES"] =>
    -- New leases are prepended. Return every retained row in token order,
    -- including expired rows that have not yet been reclaimed.
    let header := s!"OK\tLEASES\t{state.nextToken}\t{state.leases.length}"
    return (state, String.intercalate "\t" (header :: state.leases.reverse.map formatLease))
  | ["RENEW", tokStr, nowStr, ttlStr] =>
    let some tok := parseNat? tokStr | throw "BAD_TOKEN"
    let some nowSecs := parseNat? nowStr | throw "BAD_NOW"
    let some ttlSecs := parseNat? ttlStr | throw "BAD_TTL"
    let (state', ok) := renew state tok nowSecs ttlSecs
    return (state', s!"OK\tRENEW\t{formatBool ok}")
  | ["RELEASE", tokStr] =>
    let some tok := parseNat? tokStr | throw "BAD_TOKEN"
    let existed := state.leases.any (fun l => l.token == tok)
    let state' := release state tok
    return (state', s!"OK\tRELEASE\t{formatBool existed}")
  | ["EXPIRE", nowStr] =>
    let some nowSecs := parseNat? nowStr | throw "BAD_NOW"
    let before := state.leases.length
    let state' := expire state nowSecs
    let after := state'.leases.length
    return (state', s!"OK\tEXPIRE\t{before - after}\t{after}")
  | ["COUNTS", accountId] =>
    let act := activeSessions state accountId
    let fr := activeFrontier state accountId
    return (state, s!"OK\tCOUNTS\t{act}\t{fr}\t{state.nextToken}")
  | _ =>
    throw "UNKNOWN_COMMAND"

private partial def loop (stdin stdout : IO.FS.Stream) (state : PoolState) : IO Unit := do
  let line ← stdin.getLine
  if line.isEmpty then
    return ()
  let stripped := line.dropEndWhile (fun c => c == '\n' || c == '\r') |>.toString
  let trimmed := trimStr stripped
  if trimmed.isEmpty || trimmed.startsWith "#" then
    loop stdin stdout state
  else
    match handleCommand state (stripped.splitOn "\t") with
    | .ok (state', reply) =>
      stdout.putStrLn reply
      stdout.flush
      loop stdin stdout state'
    | .error code =>
      stdout.putStrLn s!"ERR\t{code}"
      stdout.flush
      loop stdin stdout state

def main : IO Unit := do
  let stdin ← IO.getStdin
  let stdout ← IO.getStdout
  loop stdin stdout emptyPoolState
