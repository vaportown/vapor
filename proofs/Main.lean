import VaporProofs.Ranking
import VaporProofs.Meter
import VaporProofs.QuotaHistory

/-!
# Vapor Lean 4 Differential Oracle CLI

Reads newline-delimited, tab-separated commands from `stdin` and prints one
tab-separated response per line to `stdout` so `vapor-core` property tests can
verify differential equivalence against the Lean 4 ranking, lease, and quota
history models.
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
  | "grok" => some .Grok
  | "agy" | "antigravity" => some .Antigravity
  | _ => none

private def formatProvider : ProviderKind → String
  | .Claude => "claude"
  | .Codex => "codex"
  | .Grok => "grok"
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

private def formatBool (b : Bool) : String :=
  if b then "1" else "0"

private def parseOptStr (s : String) : Option String :=
  let t := trimStr s
  if t == "-" || t.isEmpty then none else some t

private def parseSlot? (s : String) : Option (Option SlotState) :=
  match trimStr s with
  | "-" => some none
  | "active" => some (some .Active)
  | "parked" => some (some .Parked)
  | "switching" => some (some .Switching)
  | "profile" => some (some .Profile)
  | "invalid" => some (some .InvalidProfile)
  | _ => none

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

private def parseCause? (s : String) : Option QuotaResetCause :=
  match trimStr s with
  | "observed" => some .Observed
  | "claimed" => some .Claimed
  | _ => none

private def formatCause : QuotaResetCause → String
  | .Observed => "observed"
  | .Claimed => "claimed"

private def parseMarkKind? (s : String) : Option QuotaMarkKind :=
  match trimStr s with
  | "reset" => some .Reset
  | "limit_reached" => some .LimitReached
  | _ => none

private def formatMarkKind : QuotaMarkKind → String
  | .Reset => "reset"
  | .LimitReached => "limit_reached"

private def parseWindowName? (s : String) : Option (Option QuotaWindowName) :=
  match trimStr s with
  | "-" => some none
  | "five_hour" => some (some .FiveHour)
  | "weekly" => some (some .Weekly)
  | _ => none

private def formatWindowName : Option QuotaWindowName → String
  | none => "-"
  | some .FiveHour => "five_hour"
  | some .Weekly => "weekly"

private def formatOptNat (n : Option Nat) : String :=
  match n with
  | none => "-"
  | some v => toString v

private def formatOptStr (s : Option String) : String :=
  s.getD "-"

private def parseOptSeconds? (s : String) : Except String (Option Nat) := do
  let t := trimStr s
  if t == "-" then
    return none
  let some n := parseSeconds? t | throw "BAD_SECONDS"
  return some n

private def parseOptBps? (s : String) : Except String (Option BasisPoints) := do
  let t := trimStr s
  if t == "-" then
    return none
  let some n := parseNat? t | throw "BAD_BPS"
  if h : n ≤ bpFull then
    return some ⟨n, h⟩
  else
    throw "BPS_OUT_OF_RANGE"

private def parseNamedGroup? (s : String) : Except String NamedQuotaGroup := do
  match (trimStr s).splitOn "|" with
  | [name, fiveStr, weekStr] =>
    if name.isEmpty then throw "BAD_NAMED_GROUP"
    let five ← parseWindow? fiveStr
    let week ← parseWindow? weekStr
    return { name := name, fiveHour := five, weekly := week }
  | _ => throw "BAD_NAMED_GROUP"

private def parseSnapshot? (s : String) : Except String (Option UsageSnapshot) := do
  let t := trimStr s
  if t == "-" then
    return none
  match t.splitOn ";" with
  | obsStr :: fiveStr :: weekStr :: groupStrs =>
    let some obs := parseSeconds? obsStr | throw "BAD_OBSERVED"
    let five ← parseWindow? fiveStr
    let week ← parseWindow? weekStr
    let mut groups : List NamedQuotaGroup := []
    for gStr in groupStrs do
      let g ← parseNamedGroup? gStr
      groups := groups ++ [g]
    return some { observedAtSecs := obs, fiveHour := five, weekly := week, groups := groups }
  | _ => throw "BAD_SNAPSHOT"

private def formatMark (m : HarnessQuotaMark) : String :=
  String.intercalate ";"
    [ m.accountId
    , formatProvider m.provider
    , formatMarkKind m.kind
    , formatWindowName m.window
    , formatOptStr m.group
    , toString m.observedAtSecs
    , formatOptNat m.previousObservedAtSecs
    , formatOptNat m.scheduledResetAtSecs
    , formatOptNat (m.usedBefore.map BasisPoints.val)
    , formatOptNat (m.usedAfter.map BasisPoints.val)
    , formatOptNat m.earlyBySecs
    , (m.cause.map formatCause).getD "-"
    ]

private def parseMark? (s : String) : Except String HarnessQuotaMark := do
  match (trimStr s).splitOn ";" with
  | [ accId, provStr, kindStr, winStr, grpStr, obsStr, prevStr, schedStr
    , ubStr, uaStr, earlyStr, causeStr ] =>
    let some provider := parseProvider? provStr | throw "BAD_PROVIDER"
    let some kind := parseMarkKind? kindStr | throw "BAD_MARK_KIND"
    let some window := parseWindowName? winStr | throw "BAD_WINDOW_NAME"
    let some observed := parseSeconds? obsStr | throw "BAD_OBSERVED"
    let prevObserved ← parseOptSeconds? prevStr
    let scheduled ← parseOptSeconds? schedStr
    let usedBefore ← parseOptBps? ubStr
    let usedAfter ← parseOptBps? uaStr
    let earlyBy ← parseOptSeconds? earlyStr
    let cause ←
      if trimStr causeStr == "-" then
        pure none
      else
        match parseCause? causeStr with
        | some c => pure (some c)
        | none => throw "BAD_CAUSE"
    return {
      accountId := accId
      provider := provider
      kind := kind
      window := window
      group := parseOptStr grpStr
      observedAtSecs := observed
      previousObservedAtSecs := prevObserved
      scheduledResetAtSecs := scheduled
      usedBefore := usedBefore
      usedAfter := usedAfter
      earlyBySecs := earlyBy
      cause := cause
    }
  | _ => throw "BAD_MARK"

private def formatSummary (s : HarnessQuotaSummary) : String :=
  String.intercalate ";"
    [ s.accountId
    , formatProvider s.provider
    , formatWindowName s.window
    , formatOptStr s.group
    , toString s.resets
    , toString s.earlyResets
    , toString s.claimedResets
    , toString s.limitsReached
    , formatOptNat (s.averageUsedBefore.map BasisPoints.val)
    , formatOptNat s.lastResetAtSecs
    , formatOptNat s.lastLimitAtSecs
    ]

private def handleCommand (state : PoolState) (parts : List String) :
    Except String (PoolState × String) := do
  match parts with
  | ["RESET"] =>
    return (emptyPoolState, "OK\tRESET")
  | ["RANK_KEY", nowStr, accountId, fiveStr, weekStr] =>
    let some nowSecs := parseNat? nowStr | throw "BAD_NOW"
    let five ← parseWindow? fiveStr
    let week ← parseWindow? weekStr
    let rk := computeRankKey five week nowSecs accountId
    let out :=
      s!"OK\tRANK_KEY\t{formatBool rk.demoted}\t{formatBool rk.unscheduled}\t{rk.resetsAtSecs}\t{rk.accountId}"
    return (state, out)
  | "UPSERT" :: id :: provStr :: readyStr :: slotStr :: pinnedStr :: originStr :: defaultStr ::
      imgStr :: obsStr :: fiveStr :: weekStr :: fields =>
    let some provider := parseProvider? provStr | throw "BAD_PROVIDER"
    let some ready := parseBool? readyStr | throw "BAD_READY"
    let some slot := parseSlot? slotStr | throw "BAD_SLOT"
    let some agyDefault := parseBool? defaultStr | throw "BAD_DEFAULT"
    let some supportsImages := parseBool? imgStr | throw "BAD_IMAGES"
    let some observedAt := parseSeconds? obsStr | throw "BAD_OBSERVED"
    let five ← parseWindow? fiveStr
    let week ← parseWindow? weekStr
    let groups ← parseGroups fields
    let entry : AccountEntry :=
      { id := id
        provider := provider
        ready := ready
        slot := slot
        pinnedHost := parseOptStr pinnedStr
        origin := parseOptStr originStr
        agyDefault := agyDefault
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
    , imgStr, exclStr, reqCrossStr, polCrossStr, reserveStr ] =>
    let some nowSecs := parseNat? nowStr | throw "BAD_NOW"
    let some provider := parseProvider? provStr | throw "BAD_PROVIDER"
    let some tier := parseTier? tierStr | throw "BAD_TIER"
    let some ttlSecs := parseNat? ttlStr | throw "BAD_TTL"
    let some hasImages := parseBool? imgStr | throw "BAD_IMAGES"
    let some reqCross := parseBool? reqCrossStr | throw "BAD_REQ_CROSS"
    let some polCross := parseBool? polCrossStr | throw "BAD_POL_CROSS"
    let some reserve := parseBool? reserveStr | throw "BAD_RESERVE"
    let req : AcquireRequest :=
      { sessionId := sessionId
        hostId := hostId
        provider := provider
        tier := tier
        ttlSecs := ttlSecs
        hasQueuedImages := hasImages
        excludeAccounts := parseCsvList exclStr
        allowCrossProvider := reqCross }
    let policy : RoutingPolicy := { allowCrossProvider := polCross }
    let (state', leaseOpt) := acquirePool state req nowSecs policy reserve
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
  | ["DETECT_RESETS", accountId, provStr, atStr, causeStr, beforeStr, afterStr] =>
    let some provider := parseProvider? provStr | throw "BAD_PROVIDER"
    let some atSecs := parseSeconds? atStr | throw "BAD_AT_SECS"
    let some cause := parseCause? causeStr | throw "BAD_CAUSE"
    let before ← parseSnapshot? beforeStr
    let some after ← parseSnapshot? afterStr | throw "BAD_AFTER_SNAPSHOT"
    let marks := detectResets accountId provider before after atSecs cause
    let header := s!"OK\tDETECT_RESETS\t{marks.length}"
    return (state, String.intercalate "\t" (header :: marks.map formatMark))
  | ["LIMIT_REACHED", accountId, provStr, atStr, usageStr] =>
    let some provider := parseProvider? provStr | throw "BAD_PROVIDER"
    let some atSecs := parseSeconds? atStr | throw "BAD_AT_SECS"
    let usage ← parseSnapshot? usageStr
    let mark := limitReached accountId provider usage atSecs
    return (state, s!"OK\tLIMIT_REACHED\t{formatMark mark}")
  | "SUMMARIZE_MARKS" :: markStrs =>
    let mut marks : List HarnessQuotaMark := []
    for raw in markStrs do
      let m ← parseMark? raw
      marks := marks ++ [m]
    let summaries := summarize marks
    let header := s!"OK\tSUMMARIZE_MARKS\t{summaries.length}"
    return (state, String.intercalate "\t" (header :: summaries.map formatSummary))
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
