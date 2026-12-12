#!/usr/bin/env bash
# Proves every lemma of the Tamarin models of the device join and the group
# chain, then proves that each mutant of a rule falsifies the lemma it is
# kept for. Fails on a falsified lemma, an incomplete analysis, a
# wellformedness warning, or a mutant that is not falsified.
#
# Tools: Tamarin 1.12.0 and Maude 3.5.1, pinned by version and SHA-256. Set
# TAMARIN and MAUDE_DIR to use copies you already have; otherwise, on Linux
# x86_64, the script keeps the release archives in TOOLS_DIR (default
# ~/.cache/vapor-tamarin), checks their digests on every run, whether
# downloaded or cached, and unpacks them afresh into a temporary directory.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TOOLS_DIR="${TOOLS_DIR:-$HOME/.cache/vapor-tamarin}"

TAMARIN_VERSION="1.12.0"
TAMARIN_URL="https://github.com/tamarin-prover/tamarin-prover/releases/download/${TAMARIN_VERSION}/tamarin-prover-${TAMARIN_VERSION}-linux64-ubuntu.tar.gz"
TAMARIN_SHA256="201be06f469e47cff554df6ca93db8366fc2c69d70c61fcbd1370a1074b469c6"
MAUDE_VERSION="3.5.1"
MAUDE_URL="https://github.com/maude-lang/Maude/releases/download/Maude${MAUDE_VERSION}/Maude-${MAUDE_VERSION}-linux-x86_64.zip"
MAUDE_SHA256="72ed1ca87e3b3d0dfc6ee1436baf154bf04c45ff97d521bec040c5e8dfc8f92c"

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

# Ensures the archive at dest has the pinned digest, downloading it when
# missing. A cached archive is verified like a downloaded one.
fetch() { # url sha256 dest
    if [[ ! -f "$3" ]]; then
        local tmp
        tmp="$(mktemp "$3.XXXXXX")"
        curl -fsSL -o "$tmp" "$1"
        mv "$tmp" "$3"
    fi
    local got
    got="$(sha256_of "$3")"
    if [[ "$got" != "$2" ]]; then
        echo "SHA-256 mismatch for $3 ($1): expected $2, got $got" >&2
        rm -f "$3"
        exit 1
    fi
}

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

if [[ -z "${TAMARIN:-}" || -z "${MAUDE_DIR:-}" ]]; then
    if [[ "$(uname -s)-$(uname -m)" != "Linux-x86_64" ]]; then
        echo "Set TAMARIN and MAUDE_DIR to run the Tamarin models on this platform." >&2
        exit 1
    fi
    mkdir -p "$TOOLS_DIR"
    fetch "$TAMARIN_URL" "$TAMARIN_SHA256" "$TOOLS_DIR/tamarin-${TAMARIN_VERSION}.tar.gz"
    fetch "$MAUDE_URL" "$MAUDE_SHA256" "$TOOLS_DIR/maude-${MAUDE_VERSION}.zip"
    mkdir -p "$WORK/tamarin" "$WORK/maude"
    tar -xzf "$TOOLS_DIR/tamarin-${TAMARIN_VERSION}.tar.gz" -C "$WORK/tamarin"
    unzip -q -o "$TOOLS_DIR/maude-${MAUDE_VERSION}.zip" -d "$WORK/maude"
    chmod +x "$WORK/maude/maude"
    TAMARIN="$WORK/tamarin/tamarin-prover"
    MAUDE_DIR="$WORK/maude"
fi

export PATH="$MAUDE_DIR:$PATH"
"$TAMARIN" --version | head -2

# mutate theory out old new: copies a theory with one exact text replaced,
# and fails if the text is not there exactly once.
mutate() {
    python3 - "$1" "$2" "$3" "$4" <<'PY'
import sys
src, out, old, new = sys.argv[1:]
text = open(src).read()
if text.count(old) != 1:
    sys.exit(f"mutant text found {text.count(old)} times in {src}: {old!r}")
open(out, "w").write(text.replace(old, new))
PY
}

# unreuse theory: drops the [reuse] attributes of helper lemmas in place. A
# mutant can make a helper false, and Tamarin assumes a reused lemma
# without proving it in a run that names other lemmas, which could hide the
# attack the mutant is kept for.
unreuse() {
    python3 - "$1" <<'PY'
import sys
p = sys.argv[1]
text = open(p).read()
text = text.replace(" [reuse, use_induction]:", " [use_induction]:").replace(" [reuse]:", ":")
open(p, "w").write(text)
PY
}

status=0

# prove label theory lemma...: each named lemma must be verified; with no
# lemma named, every lemma of the theory must be.
prove() {
    local label="$1" theory="$2"
    shift 2
    local args=(--prove)
    if [[ $# -gt 0 ]]; then
        args=()
        for l in "$@"; do args+=("--prove=$l"); done
    fi
    echo "==> Proving $label..."
    local out="$WORK/out"
    # The derivation check of the join's short-code equations takes longer
    # than Tamarin's default of 5 seconds.
    "$TAMARIN" --derivcheck-timeout=300 "${args[@]}" "$theory" >"$out" 2>&1 || true
    sed -n '/summary of summaries/,$p' "$out"
    local ok=1
    if ! grep -q "summary of summaries" "$out" \
        || grep -q "wellformedness check failed" "$out"; then
        ok=0
    elif [[ $# -eq 0 ]]; then
        grep -Eq "falsified|analysis incomplete" "$out" && ok=0
    else
        for l in "$@"; do
            grep -Eq "^ *$l \((all-traces|exists-trace)\): verified" "$out" || ok=0
        done
    fi
    if [[ $ok -eq 0 ]]; then
        echo "==> $label: not every lemma was proved." >&2
        tail -40 "$out" >&2
        status=1
    fi
}

# falsify label theory lemma...: each named lemma must be falsified (for an
# exists-trace lemma: no run is found).
falsify() {
    local label="$1" theory="$2"
    shift 2
    local args=()
    for l in "$@"; do args+=("--prove=$l"); done
    echo "==> Expecting $label to falsify $*..."
    local out="$WORK/out"
    "$TAMARIN" "${args[@]}" "$theory" >"$out" 2>&1 || true
    for l in "$@"; do
        grep -E "^ *$l \(" "$out" || true
        if ! grep -Eq "^ *$l \((all-traces|exists-trace)\): falsified" "$out"; then
            echo "==> $label: $l was not falsified." >&2
            tail -40 "$out" >&2
            status=1
        fi
    done
}

J="$SCRIPT_DIR/join.spthy"
G="$SCRIPT_DIR/group.spthy"
RC="$SCRIPT_DIR/recovery.spthy"

# TAMARIN_SET picks what to run: "join", "group", "mutants" (or its three CI
# slices "mutants-join", "mutants-seal", and "mutants-rotate"), "recovery", or
# "all" (the default).
TAMARIN_SET="${TAMARIN_SET:-all}"
case "$TAMARIN_SET" in
    join | group | mutants | mutants-join | mutants-seal | mutants-rotate | recovery | all) ;;
    *)
        echo "TAMARIN_SET must be join, group, mutants, mutants-join, mutants-seal, mutants-rotate, recovery, or all, not $TAMARIN_SET." >&2
        exit 1
        ;;
esac

# A copy of the join without the short-code equations. They only add to
# what the relay can do, so a run that completes without them completes
# with them, and an attack found without them is an attack with them.
mutate "$J" "$WORK/join-noeq.spthy" \
    "equations: short(code(pN, pA, rN, grind(<pN, pA, rN, hd, t>), hd)) = t,
           short(code(pN, pA, grind(<pN, pA, rA, hd, t>), rA, hd)) = t" ""

if [[ "$TAMARIN_SET" == join || "$TAMARIN_SET" == all ]]; then
    # The join's security lemmas, with the short-code equations.
    prove "join.spthy" "$J" relay_key_never_added add_needs_both_confirmations \
        joined_agrees_with_approver epoch_key_secret

    # The join's runs complete. Proved on the copy without the short-code
    # equations: with them, Tamarin does not end the search for a run.
    prove "join.spthy runs" "$WORK/join-noeq.spthy" join_possible join_possible_qr
fi

if [[ "$TAMARIN_SET" == group || "$TAMARIN_SET" == all ]]; then
    prove "group.spthy" "$G"
fi

if [[ "$TAMARIN_SET" == recovery || "$TAMARIN_SET" == all ]]; then
    # Replacing the recovery key, and the recovery proof session.
    prove "recovery.spthy" "$RC"

    # Each mutant must falsify the lemma it is kept for (see sync-models.md).
    mutate "$RC" "$WORK/rec-no-member.spthy" \
        "!MemberBefore(D, p, spk), !WaitOver(D, p, nk) ]" "In(spk), !WaitOver(D, p, nk) ]"
    falsify "recovery confirmed without the proposal-time member check" \
        "$WORK/rec-no-member.spthy" confirm_by_member_before
    mutate "$RC" "$WORK/rec-late-member.spthy" "AddedN(D, k) @ a & AcceptPropose(D, p, nk) @ b & a < b" \
        "AddedN(D, k) @ a & AcceptPropose(D, p, nk) @ b"
    falsify "recovery counting a device added after the proposal as a member" \
        "$WORK/rec-late-member.spthy" post_proposal_device_never_confirms
    mutate "$RC" "$WORK/rec-no-wait.spthy" \
        "!MemberBefore(D, p, spk), !WaitOver(D, p, nk) ]" "!MemberBefore(D, p, spk) ]"
    falsify "recovery confirmed without the device's own wait" \
        "$WORK/rec-no-wait.spthy" confirm_after_own_wait
    mutate "$RC" "$WORK/rec-refound-keeps.spthy" \
        "Ended(D, p), RefoundAccepted(D, r) ]->
    [ ]" \
        "Ended(D, p), RefoundAccepted(D, r) ]->
    [ Pending(D, p, nk, pr) ]"
    falsify "a refound that leaves the pending change" \
        "$WORK/rec-refound-keeps.spthy" ended_never_confirmed
    mutate "$RC" "$WORK/rec-read-consumes.spthy" \
        "[ !SessionOpen(s, rpk) ] --[ SessionRead(s) ]->" \
        "[ !SessionOpen(s, rpk), SessionWrite(s, rpk) ] --[ SessionRead(s) ]->"
    falsify "proof session consumed by a sync read" \
        "$WORK/rec-read-consumes.spthy" proof_read_then_refound
    mutate "$RC" "$WORK/rec-nonce-1.spthy" "[ Nonce(n), !RelayRk(rpk)" "[ !Nonce(n), !RelayRk(rpk)"
    mutate "$WORK/rec-nonce-1.spthy" "$WORK/rec-nonce.spthy" "[ Nonce(~n), Out(~n) ]" "[ !Nonce(~n), Out(~n) ]"
    falsify "proof nonce not consumed" "$WORK/rec-nonce.spthy" proof_not_replayed
    mutate "$RC" "$WORK/rec-no-proof-check.spthy" \
        "  --[ Eq(verify(sig, <'vapor-recovery-proof-v1', 'owner', 'origin', n>, rpk), true),
      SessionStart" "  --[ SessionStart"
    falsify "relay that does not verify the recovery proof" \
        "$WORK/rec-no-proof-check.spthy" proof_needs_recovery_key
    mutate "$RC" "$WORK/rec-write-1.spthy" "[ !SessionOpen(~s, rpk), SessionWrite(~s, rpk) ]" \
        "[ !SessionOpen(~s, rpk), !SessionWrite(~s, rpk) ]"
    mutate "$WORK/rec-write-1.spthy" "$WORK/rec-write.spthy" "[ SessionWrite(s, rpk), In(<v, sig>) ]" \
        "[ !SessionWrite(s, rpk), In(<v, sig>) ]"
    falsify "proof session whose write is not consumed" \
        "$WORK/rec-write.spthy" proof_only_refound
    mutate "$RC" "$WORK/rec-proof-1.spthy" "Out(sign(<'vapor-recovery-proof-v1', 'owner', 'origin', n>, rk))" \
        "Out(sign(n, rk))"
    mutate "$WORK/rec-proof-1.spthy" "$WORK/rec-proof-untagged.spthy" \
        "Eq(verify(sig, <'vapor-recovery-proof-v1', 'owner', 'origin', n>, rpk), true)" \
        "Eq(verify(sig, n, rpk), true)"
    falsify "recovery proof signed over the bare nonce" \
        "$WORK/rec-proof-untagged.spthy" no_confusion_refound
    mutate "$RC" "$WORK/rec-read-1.spthy" "Out(sign(<'vapor-removed-read-v1', c>, ka))" "Out(sign(c, ka))"
    mutate "$WORK/rec-read-1.spthy" "$WORK/rec-read-untagged.spthy" \
        "Eq(verify(sig, <'vapor-removed-read-v1', c>, pkA), true)" "Eq(verify(sig, c, pkA), true)"
    falsify "removed device's read signed over the bare challenge" \
        "$WORK/rec-read-untagged.spthy" no_confusion_confirm
    mutate "$RC" "$WORK/rec-item-1.spthy" "Out(<m, sign(<'vapor-item-v1', m>, ka)>)" "Out(<m, sign(m, ka)>)"
    mutate "$WORK/rec-item-1.spthy" "$WORK/rec-item-untagged.spthy" \
        "Eq(verify(sig, <'vapor-item-v1', m>, pkA), true)" "Eq(verify(sig, m, pkA), true)"
    falsify "item signed over the bare content" \
        "$WORK/rec-item-untagged.spthy" no_confusion_confirm
    mutate "$RC" "$WORK/rec-item-group.spthy" \
        "Eq(verify(sig, <'vapor-item-v1', m>, pkA), true)" "Eq(verify(sig, <'vapor-group-v1', m>, pkA), true)"
    falsify "member accepting an item that verifies under the version tag" \
        "$WORK/rec-item-group.spthy" no_confusion_item
fi

if [[ "$TAMARIN_SET" == mutants || "$TAMARIN_SET" == mutants-join || "$TAMARIN_SET" == all ]]; then
    # Each mutant must falsify the lemma it is kept for (see sync-models.md).
    # Only the commitment mutant needs the short-code equations (the relay
    # chooses its nonce to match a code); falsifying both lemmas in one run
    # saturates the equations once. The others start from the copy without
    # them, where Tamarin finds the attack faster.
    mutate "$J" "$WORK/join-no-commit.spthy" "Eq(C, h(<'commit', pkN, rN>)), " ""
    unreuse "$WORK/join-no-commit.spthy"
    falsify "join without the commitment check" "$WORK/join-no-commit.spthy" \
        relay_key_never_added add_needs_both_confirmations
    mutate "$WORK/join-noeq.spthy" "$WORK/join-no-mac.spthy" "Eq(m, mac(~rA, <'qr', pkN, pkA, head>)), " ""
    unreuse "$WORK/join-no-mac.spthy"
    falsify "join without the QR MAC check" "$WORK/join-no-mac.spthy" relay_key_never_added
    mutate "$WORK/join-noeq.spthy" "$WORK/join-no-verify.spthy" "Eq(verify(sig, v, pkA), true), Joined" "Joined"
    unreuse "$WORK/join-no-verify.spthy"
    falsify "join accepting an unsigned addition" "$WORK/join-no-verify.spthy" joined_agrees_with_approver
    mutate "$WORK/join-noeq.spthy" "$WORK/join-clear-epoch.spthy" "Out(<v, sign(v, ltkA), aenc(~ek, pkN)>) ]" \
        "Out(<v, sign(v, ltkA), aenc(~ek, pkN)>), Out(~ek) ]"
    unreuse "$WORK/join-clear-epoch.spthy"
    falsify "join sending the epoch key unsealed" "$WORK/join-clear-epoch.spthy" epoch_key_secret
    mutate "$G" "$WORK/group-no-verify.spthy" \
        "NIn(D, x, 'AB'), Eq(verify(sig, v, spk), true)," "NIn(D, x, 'AB'),"
    unreuse "$WORK/group-no-verify.spthy"
    falsify "group accepting an unsigned addition" "$WORK/group-no-verify.spthy" no_member_without_a_person
fi

if [[ "$TAMARIN_SET" == mutants || "$TAMARIN_SET" == mutants-seal || "$TAMARIN_SET" == all ]]; then
    mutate "$G" "$WORK/group-seal-puppet.spthy" \
        "Out(aenc(~e2, pkA)), Out(aenc(~e2, pkB)), Out(aenc(~e2, rpk)) ]

restriction Only_A_or_B_remove" \
        "Out(aenc(~e2, pkA)), Out(aenc(~e2, pkB)), Out(aenc(~e2, rpk)), Out(aenc(~e2, x)) ]

restriction Only_A_or_B_remove"
    unreuse "$WORK/group-seal-puppet.spthy"
    falsify "group sealing to a device R added" "$WORK/group-seal-puppet.spthy" removed_cannot_read_new_epoch
fi

if [[ "$TAMARIN_SET" == mutants || "$TAMARIN_SET" == mutants-rotate || "$TAMARIN_SET" == all ]]; then
    mutate "$G" "$WORK/group-rotate-member.spthy" \
        "[ View(D, hd, sR, x, by, rpk), In(<v, sig>) ]
  --[ NIn(D, x, by), Eq(verify(sig, v, rpk), true), AcceptRotate" \
        "[ View(D, hd, sR, x, by, rpk), In(<v, sig>), !Pk(S, spk) ]
  --[ NIn(D, x, by), Eq(verify(sig, v, spk), true), AcceptRotate"
    unreuse "$WORK/group-rotate-member.spthy"
    falsify "group rotating on a member's signature" "$WORK/group-rotate-member.spthy" recovery_key_not_swapped
fi

exit "$status"
