#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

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
    JAR_PATH="/tmp/tla2tools.jar"
    echo "==> CI=true: downloading tla2tools.jar to $JAR_PATH..."
    curl -fsSL -o "$JAR_PATH" \
        "https://github.com/tlaplus/tlaplus/releases/latest/download/tla2tools.jar"
else
    echo "==> tla2tools.jar not found (set TLA2TOOLS_JAR or install to ~/.local/share/tla2tools.jar); skipping TLC."
    exit 0
fi

TMP_META="$(mktemp -d)"
trap 'rm -rf "$TMP_META"' EXIT

echo "==> Running TLC on InPlaceRotation.tla..."
(
    cd "$SCRIPT_DIR"
    java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
        -deadlock -workers auto -metadir "$TMP_META/rotation" \
        -config InPlaceRotation.cfg InPlaceRotation.tla
)

echo "==> Running TLC on PoolLease.tla..."
(
    cd "$SCRIPT_DIR"
    java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
        -deadlock -workers auto -metadir "$TMP_META/pool" \
        -config PoolLease.cfg PoolLease.tla
)

echo "==> Running TLC on MissionPass.tla..."
(
    cd "$SCRIPT_DIR"
    java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
        -deadlock -workers auto -metadir "$TMP_META/mission" \
        -config MissionPass.cfg MissionPass.tla
)

echo "==> Running TLC on NotificationRecord.tla..."
(
    cd "$SCRIPT_DIR"
    java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
        -deadlock -workers auto -metadir "$TMP_META/notification" \
        -config NotificationRecord.cfg NotificationRecord.tla
)

echo "==> Running TLC on NotificationRecord.tla with the writer check removed (must fail)..."
MUTANT_OUT="$TMP_META/notification-mutant.log"
if (
    cd "$SCRIPT_DIR"
    java -XX:+UseParallelGC -cp "$JAR_PATH" tlc2.TLC \
        -deadlock -workers auto -metadir "$TMP_META/notification-mutant" \
        -config NotificationRecordMutant.cfg NotificationRecord.tla
) >"$MUTANT_OUT" 2>&1; then
    echo "The mutant model passed: RequestIdIsOneWriters cannot fail." >&2
    exit 1
fi
if ! grep -q "Invariant RequestIdIsOneWriters is violated" "$MUTANT_OUT"; then
    cat "$MUTANT_OUT" >&2
    echo "The mutant model failed for another reason." >&2
    exit 1
fi
echo "==> The mutant model fails RequestIdIsOneWriters, as it must."

echo "==> All TLA+ checks and trace validations passed."
