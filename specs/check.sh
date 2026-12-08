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

echo "==> Running trace validator self-test..."
python3 "$SCRIPT_DIR/validate_trace.py" --self-test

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
    "GroupMerge.tla GroupMerge.cfg"
)

# Counterexamples kept on purpose: each configuration must still fail with
# the named invariant, so a change that hides the failure is noticed. See
# sync-models.md for what each one shows.
FAIL=(
    "SyncMerge.tla SyncMergeLegacyFence.cfg Converge"
    "ClockSkew.tla ClockSkewAlways.cfg LaterEditWins"
    "ClockSkew.tla ClockSkewFlagWithReleased.cfg LaterEditWins"
    "ClockRepair.tla ClockRepairAsWritten.cfg RepairConverges"
    "OwnRecord.tla OwnRecordScrubTie.cfg ScrubHolds"
    "Removal.tla RemovalAtStamp.cfg NoPostRemovalData"
    "Removal.tla RemovalFreezeMax.cfg NoPostRemovalData"
    "Removal.tla RemovalNoRejudge.cfg Converge"
    "Removal.tla RemovalAckThenDrop.cfg NoSilentEpochDrop"
    "GroupMerge.tla GroupMergeTwoHeads.cfg StolenStaysOut"
    "GroupMerge.tla GroupMergeTwoHeadsRevive.cfg NoRevival"
    "GroupMerge.tla GroupMergeProcedure.cfg OnlyTrustedRemove"
    "GroupMerge.tla GroupMergeProcedureSeenAdd.cfg SeenAddStands"
    "GroupMerge.tla GroupMergeEpochNumber.cfg NoSilentEpochDrop"
)

for entry in "${PASS[@]}"; do
    read -r module config <<<"$entry"
    echo "==> Running TLC on $module with $config..."
    tlc "$module" "$config"
done

for entry in "${FAIL[@]}"; do
    read -r module config invariant <<<"$entry"
    echo "==> Expecting $config to violate $invariant..."
    out="$TMP_META/$config.out"
    if tlc "$module" "$config" >"$out" 2>&1; then
        cat "$out"
        echo "$config passed, but it is kept as a counterexample to $invariant." >&2
        exit 1
    fi
    if ! grep -q "Invariant $invariant is violated" "$out"; then
        cat "$out"
        echo "$config failed, but not by violating $invariant." >&2
        exit 1
    fi
    grep -E "^State [0-9]+: <" "$out" | sed 's/ line [0-9].*//' | sed 's/^/    /'
done

echo "==> All TLA+ checks and trace validations passed."
