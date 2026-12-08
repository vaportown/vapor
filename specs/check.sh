#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TLA2TOOLS_VERSION="v1.8.0"
TLA2TOOLS_SHA256="28db9aefb82351b746c3d87cfab58a9c82ae704ebcc9ee7544b79e68462d6f1b"

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

# TLA_SET picks what to run: "main" (every configuration but the heavy
# ones, with the trace validator), "group" (the heavy ones, which CI runs
# in a job of their own), or "all" (the default).
TLA_SET="${TLA_SET:-all}"
case "$TLA_SET" in
    main | group | all) ;;
    *)
        echo "TLA_SET must be main, group, or all, not $TLA_SET." >&2
        exit 1
        ;;
esac

if [[ "$TLA_SET" != "group" ]]; then
    echo "==> Running trace validator self-test..."
    python3 "$SCRIPT_DIR/validate_trace.py" --self-test
fi

find_tla2tools() {
    if [[ -n "${TLA2TOOLS_JAR:-}" && -f "$TLA2TOOLS_JAR" ]]; then
        echo "$TLA2TOOLS_JAR"
        return 0
    fi
    local candidates=(
        "/tmp/tla2tools.jar"
        "$HOME/.local/share/tla2tools.jar"
        "/opt/homebrew/share/tla2tools.jar"
        "/usr/local/lib/tla2tools.jar"
    )
    for c in "${candidates[@]}"; do
        if [[ -f "$c" ]]; then
            echo "$c"
            return 0
        fi
    done
    return 1
}

if ! java -version >/dev/null 2>&1; then
    if [[ "${CI:-false}" == "true" ]]; then
        echo "Formal CI requires a Java runtime to check every model." >&2
        exit 1
    fi
    echo "==> Java runtime not installed; skipping TLC model checking."
    exit 0
fi

JAR_PATH=""
if JAR_PATH="$(find_tla2tools)"; then
    echo "==> Found tla2tools.jar at $JAR_PATH"
elif [[ "${CI:-false}" == "true" ]]; then
    JAR_PATH="$HOME/.local/share/tla2tools.jar"
    mkdir -p "$(dirname "$JAR_PATH")"
    echo "==> CI=true: downloading tla2tools.jar ${TLA2TOOLS_VERSION} to $JAR_PATH..."
    curl -fsSL -o "$JAR_PATH" \
        "https://github.com/tlaplus/tlaplus/releases/download/${TLA2TOOLS_VERSION}/tla2tools.jar"
else
    echo "==> tla2tools.jar not found (set TLA2TOOLS_JAR or install to ~/.local/share/tla2tools.jar); skipping TLC."
    exit 0
fi

if [[ "${CI:-false}" == "true" ]]; then
    got="$(sha256_of "$JAR_PATH")"
    if [[ "$got" != "$TLA2TOOLS_SHA256" ]]; then
        echo "tla2tools.jar SHA-256 mismatch: expected $TLA2TOOLS_SHA256 (${TLA2TOOLS_VERSION}), got $got" >&2
        exit 1
    fi
fi

TMP_META="$(mktemp -d)"
trap 'rm -rf "$TMP_META"' EXIT

tlc() { # module config
    (
        cd "$SCRIPT_DIR"
        java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
            -deadlock -workers auto -cleanup -noGenerateSpecTE -metadir "$TMP_META/$2" \
            -config "$2" "$1"
    )
}

# Models that must pass: module and configuration.
PASS=(
    "InPlaceRotation.tla InPlaceRotation.cfg"
    "PoolLease.tla PoolLease.cfg"
    "MissionPass.tla MissionPass.cfg"
    "SyncMerge.tla SyncMerge.cfg"
    "ClockSkew.tla ClockSkew.cfg"
    "ClockSkew.tla ClockSkewAllNew.cfg"
    "ClockRepair.tla ClockRepair.cfg"
    "OwnRecord.tla OwnRecord.cfg"
    "OwnRecord.tla OwnRecordNewBuild.cfg"
    "Removal.tla Removal.cfg"
    "Removal.tla RemovalLate.cfg"
    "GroupMerge.tla GroupMergeTwoAdded.cfg"
)

# The fork rule at four versions with merges of merge versions: the one
# configuration that takes minutes.
HEAVY=(
    "GroupMerge.tla GroupMerge.cfg"
)

# Configurations that must fail, one per line: module|config|property|trace.
# Three kinds, all listed in sync-models.md:
#   counterexamples to a rule the design had (kept so a change that hides
#   the failure is noticed);
#   mutants: the rule with one part changed, which must break the named
#   property (so the property is not true whatever the rule says);
#   witnesses: an invariant that says an interesting state is never reached,
#   which must fail (so the passing configurations do reach it).
# The run must fail by violating the named property, and when a trace
# pattern is given, the counterexample must match it (an extended regular
# expression over TLC's output, whitespace folded), so that a different, shorter failure cannot
# stand in for the one the entry is about.
FAIL=(
    # Counterexamples.
    "SyncMerge.tla|SyncMergeLegacyFence.cfg|Converge|"
    "ClockSkew.tla|ClockSkewAlways.cfg|LaterEditWins|"
    "ClockSkew.tla|ClockSkewFlagWithReleased.cfg|LaterEditWins|"
    "ClockRepair.tla|ClockRepairAsWritten.cfg|RepairConverges|"
    "OwnRecord.tla|OwnRecordScrubTie.cfg|ScrubHolds|"
    "Removal.tla|RemovalAtStamp.cfg|NoPostRemovalData|"
    "Removal.tla|RemovalFreezeMax.cfg|NoPostRemovalData|"
    "Removal.tla|RemovalNoRejudge.cfg|Converge|"
    "Removal.tla|RemovalAckThenDrop.cfg|NoSilentEpochDrop|"
    "Removal.tla|RemovalDigest.cfg|HonestRowsKept|<Remove"
    "GroupMerge.tla|GroupMergeTwoHeads.cfg|StolenStaysOut|"
    "GroupMerge.tla|GroupMergeTwoHeadsRevive.cfg|NoRevival|"
    "GroupMerge.tla|GroupMergeProcedure.cfg|OnlyTrustedRemove|"
    "GroupMerge.tla|GroupMergeProcedureSeenAdd.cfg|SeenAddStands|"
    "GroupMerge.tla|GroupMergeConcurrent4.cfg|OnlyTrustedRemove|kind \\|-> \"remove\", st \\|-> \\[[^]]*\\] \\], signer \\|-> \"X\""
    "GroupMerge.tla|GroupMergeEpochNumber.cfg|NoSilentEpochDrop|"
    # Mutants.
    "SyncMerge.tla|SyncMergeTieIncoming.cfg|Converge|"
    "SyncMerge.tla|SyncMergeTieIncomingLost.cfg|NoLostUpdate|"
    "ClockSkew.tla|ClockSkewFlagStaysOn.cfg|LaterEditWins|<SignIn"
    "ClockSkew.tla|ClockSkewTieIncoming.cfg|Converge|"
    "ClockRepair.tla|ClockRepairAsWrittenOrder.cfg|RepairKeepsOrder|"
    "ClockRepair.tla|ClockRepairNone.cfg|PostRepairWriteWins|<Write"
    "ClockRepair.tla|ClockRepairRecompute.cfg|PostRepairWriteWins|<Write"
    "ClockRepair.tla|ClockRepairLyingR.cfg|PostRepairWriteWins|<Write"
    "OwnRecord.tla|OwnRecordHostId.cfg|OwnRecordKept|hid \\|-> \"O\""
    "Removal.tla|RemovalCounter.cfg|NoPostRemovalData|after \\|-> TRUE"
    "Removal.tla|RemovalChainWithheld.cfg|HonestRowsKept|<Remove"
    "GroupMerge.tla|GroupMergeNoCascade.cfg|PuppetGone|kind \\|-> \"add\", st \\|-> \\[[^]]*\\] \\], signer \\|-> \"R\""
    "GroupMerge.tla|GroupMergeBaseOnly.cfg|MergeNeutral|"
    "GroupMerge.tla|GroupMergeUnseen.cfg|NoAddByRemoved|"
    "GroupMerge.tla|GroupMergeTwoHeadsStick.cfg|RemovalsStick|"
    # Witnesses.
    "ClockSkew.tla|ClockSkewReachFlag.cfg|NeverFlagOn|"
    "ClockSkew.tla|ClockSkewReachFlagOff.cfg|NeverFlagTurnedOff|<SignIn"
    "ClockSkew.tla|ClockSkewReachHold.cfg|NeverHeld|"
    "ClockRepair.tla|ClockRepairReach.cfg|NeverRewrote|"
    "Removal.tla|RemovalReach.cfg|NeverForgedDelivered|after \\|-> TRUE"
    "GroupMerge.tla|GroupMergeReachHeads.cfg|NeverThreeHeads|"
    "GroupMerge.tla|GroupMergeReachMerge.cfg|NeverMergeVersion|"
    "GroupMerge.tla|GroupMergeReachCrissCross.cfg|NeverCrissCross|"
)

if [[ "$TLA_SET" != "main" ]]; then
    for entry in "${HEAVY[@]}"; do
        read -r module config <<<"$entry"
        echo "==> Running TLC on $module with $config..."
        tlc "$module" "$config"
    done
fi

if [[ "$TLA_SET" == "group" ]]; then
    echo "==> The heavy TLA+ checks passed."
    exit 0
fi

for entry in "${PASS[@]}"; do
    read -r module config <<<"$entry"
    echo "==> Running TLC on $module with $config..."
    tlc "$module" "$config"
done

for entry in "${FAIL[@]}"; do
    IFS='|' read -r module config property pattern <<<"$entry"
    echo "==> Expecting $config to violate $property..."
    out="$TMP_META/$config.out"
    if tlc "$module" "$config" >"$out" 2>&1; then
        cat "$out"
        echo "$config passed, but it must violate $property." >&2
        exit 1
    fi
    if ! grep -Eq "(Invariant|property) $property is violated" "$out"; then
        cat "$out"
        echo "$config failed, but not by violating $property." >&2
        exit 1
    fi
    # The pattern is matched against the output with whitespace runs
    # folded to one space, since TLC prints a record over several lines.
    if [[ -n "$pattern" ]] && ! tr -s ' \n\t' '   ' <"$out" | grep -Eq "$pattern"; then
        cat "$out"
        echo "$config violated $property, but its counterexample does not match: $pattern" >&2
        exit 1
    fi
    grep -E "^State [0-9]+: <" "$out" | sed 's/ line [0-9].*//' | sed 's/^/    /'
done

echo "==> All TLA+ checks and trace validations passed."
