#!/bin/sh
set -eu

REPO="vaportown/vapor"
INSTALL_DIR="${VAPOR_INSTALL_DIR:-$HOME/.local/bin}"

log() {
    printf '%s\n' "$*"
}

err() {
    printf 'vapor install error: %s\n' "$*" >&2
    exit 1
}

need_cmd() {
    if ! command -v "$1" >/dev/null 2>&1; then
        err "required command not found: $1"
    fi
}

# The x86_64-unknown-linux-gnu archive needs this glibc or later. scripts/check-linux-gnu-abi.py
# holds every release to the same floor. Other x86-64 Linux systems get the static
# x86_64-unknown-linux-musl archive, which needs no C library from the system.
GLIBC_FLOOR=2.39

# True when MAJOR.MINOR version $1 is at least $2.
version_at_least() {
    have_major=${1%%.*}
    have_minor=${1#*.}
    have_minor=${have_minor%%[!0-9]*}
    need_major=${2%%.*}
    need_minor=${2#*.}
    need_minor=${need_minor%%[!0-9]*}
    [ "$have_major" -gt "$need_major" ] || { [ "$have_major" -eq "$need_major" ] && [ "$have_minor" -ge "$need_minor" ]; }
}

# Choose the x86-64 Linux archive from the output of `ldd --version` (empty when there is
# no ldd). Prints the target, a tab, and the reason.
linux_x86_64_target() {
    case "$1" in
        *musl*)
            printf '%s\t%s\n' "x86_64-unknown-linux-musl" "the C library is musl"
            return
            ;;
        "")
            printf '%s\t%s\n' "x86_64-unknown-linux-musl" "no ldd reports the C library"
            return
            ;;
    esac
    glibc="$(printf '%s\n' "$1" | sed -n '1s/.* \([0-9][0-9]*\.[0-9][0-9]*\)$/\1/p')"
    if [ -z "$glibc" ]; then
        printf '%s\t%s\n' "x86_64-unknown-linux-musl" "ldd reports no glibc version"
    elif version_at_least "$glibc" "$GLIBC_FLOOR"; then
        printf '%s\t%s\n' "x86_64-unknown-linux-gnu" "glibc $glibc meets the $GLIBC_FLOOR the glibc build needs"
    else
        printf '%s\t%s\n' "x86_64-unknown-linux-musl" "glibc $glibc is older than the $GLIBC_FLOOR the glibc build needs"
    fi
}

# Prints the target, a tab, and the reason it was chosen.
detect_target() {
    if [ -n "${VAPOR_TARGET:-}" ]; then
        case "$VAPOR_TARGET" in
            aarch64-apple-darwin | x86_64-unknown-linux-gnu | x86_64-unknown-linux-musl | aarch64-unknown-linux-musl)
                printf '%s\t%s\n' "$VAPOR_TARGET" "VAPOR_TARGET is set"
                return
                ;;
            *)
                err "unsupported VAPOR_TARGET: ${VAPOR_TARGET}"
                ;;
        esac
    fi
    os="$(uname -s)"
    arch="$(uname -m)"

    case "${os}/${arch}" in
        Darwin/arm64)
            printf '%s\t%s\n' "aarch64-apple-darwin" "macOS on Apple silicon"
            ;;
        Linux/x86_64)
            ldd_output=""
            if command -v ldd >/dev/null 2>&1; then
                # musl's ldd prints its version to stderr and exits with status 1.
                ldd_output="$(ldd --version 2>&1 || true)"
            fi
            linux_x86_64_target "$ldd_output"
            ;;
        Linux/aarch64 | Linux/arm64)
            printf '%s\t%s\n' "aarch64-unknown-linux-musl" "the only ARM64 Linux build, static"
            ;;
        *)
            err "unsupported platform: ${os}/${arch} (supported: Darwin/arm64, Linux/x86_64, Linux/aarch64)"
            ;;
    esac
}

resolve_version() {
    if [ -n "${VAPOR_VERSION:-}" ]; then
        printf '%s\n' "$VAPOR_VERSION"
        return
    fi

    latest_url="$(curl -fsSL -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")" || \
        err "failed to query latest release from GitHub"

    tag="${latest_url##*/}"
    case "$tag" in
        v*)
            printf '%s\n' "$tag"
            ;;
        *)
            err "could not determine latest release tag (got '${tag}'). Install from source with: cargo install --git https://github.com/${REPO}.git vapor vapord"
            ;;
    esac
}

sha256_file() {
    file="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$file" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$file" | awk '{print $1}'
    else
        err "neither sha256sum nor shasum found to verify checksum"
    fi
}

main() {
    need_cmd curl
    need_cmd tar
    need_cmd awk
    need_cmd mktemp

    tab="$(printf '\t')"
    choice="$(detect_target)"
    target="${choice%%"$tab"*}"
    reason="${choice#*"$tab"}"
    version="$(resolve_version)"
    archive="vapor-${version}-${target}.tar.gz"
    base_url="https://github.com/${REPO}/releases/download/${version}"

    tmpdir="$(mktemp -d)"
    stage_dir=""
    publishing=false
    cleanup() {
        status=$?
        trap - EXIT
        trap '' HUP INT TERM
        restore_failed=false
        if [ "$publishing" = true ]; then
            # The destination lock is still held. A staged file disappears only
            # after its atomic rename. Restore exactly the names already published.
            for name in vapord vapor vapor-plugin-host "$trail_name"; do
                [ -n "$name" ] && [ ! -e "$stage_dir/$name" ] || continue
                if [ -e "$stage_dir/previous/$name" ] || [ -L "$stage_dir/previous/$name" ]; then
                    mv -f "$stage_dir/previous/$name" "$INSTALL_DIR/$name" || restore_failed=true
                elif [ -f "$stage_dir/previous/absent-$name" ]; then
                    rm -f "$INSTALL_DIR/$name" || restore_failed=true
                fi
            done
        fi
        if [ "$restore_failed" = true ]; then
            printf '%s\n' "Previous Vapor files are in $stage_dir/previous. Retry the installer." >&2
            status=1
        elif [ -n "$stage_dir" ]; then
            # This private directory was created by this invocation on the destination filesystem.
            rm -rf "$stage_dir"
        fi
        rm -rf "$tmpdir"
        exit "$status"
    }
    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM

    log "Installing vapor ${version} for ${target}: ${reason} (set VAPOR_TARGET to choose another build)..."
    if ! curl -fsSL "${base_url}/${archive}" -o "${tmpdir}/${archive}"; then
        # Releases before the static x86-64 archive publish only the glibc build.
        [ "$target" = x86_64-unknown-linux-musl ] && [ -z "${VAPOR_TARGET:-}" ] || \
            err "failed to download ${base_url}/${archive}"
        target=x86_64-unknown-linux-gnu
        archive="vapor-${version}-${target}.tar.gz"
        log "Release ${version} has no static x86-64 archive; installing ${target}, which needs glibc ${GLIBC_FLOOR} or later..."
        curl -fsSL "${base_url}/${archive}" -o "${tmpdir}/${archive}" || \
            err "failed to download ${base_url}/${archive}"
    fi
    curl -fsSL "${base_url}/SHA256SUMS" -o "${tmpdir}/SHA256SUMS" || \
        err "failed to download ${base_url}/SHA256SUMS"

    expected="$(awk -v name="$archive" '$2 == name { print $1; exit }' "${tmpdir}/SHA256SUMS")"
    if [ -z "$expected" ]; then
        err "checksum for ${archive} not found in SHA256SUMS"
    fi

    actual="$(sha256_file "${tmpdir}/${archive}")"
    if [ "$expected" != "$actual" ]; then
        err "checksum mismatch for ${archive}: expected ${expected}, got ${actual}"
    fi
    log "Verified SHA-256 checksum."

    tar -xzf "${tmpdir}/${archive}" -C "$tmpdir"
    extract_dir="${tmpdir}/vapor-${version}-${target}"
    for name in vapor vapord; do
        if [ ! -f "$extract_dir/$name" ] || [ -L "$extract_dir/$name" ]; then
            err "expected a regular $name executable in the release"
        fi
    done
    shared_runtime=false
    case "$version" in
        v0.[0-6].*) ;; # These releases ship independent CLI and daemon images.
        *)
            [ "$extract_dir/vapor" -ef "$extract_dir/vapord" ] || err "release runtime links do not match"
            [ -f "$extract_dir/vapor-plugin-host" ] && [ ! -L "$extract_dir/vapor-plugin-host" ] || err "missing plugin host"
            [ ! "$extract_dir/vapor" -ef "$extract_dir/vapor-plugin-host" ] || err "plugin host must have its own executable"
            shared_runtime=true
            ;;
    esac

    # Older Vapor releases predate the Trail bundle. A current archive must be complete.
    trail_name=""
    # Older releases carry the Python zipapp (`.pyz`). Newer ones carry the trail binary.
    for candidate in "${extract_dir}"/vapor-trail-*; do
        [ -f "$candidate" ] || continue
        [ -z "$trail_name" ] || err "release archive has multiple Vapor Trail companions"
        trail_name="${candidate##*/}"
    done
    if [ -z "$trail_name" ]; then
        case "$version" in
            v0.[0-5].*|v0.6.0|v0.6.1) ;;
            *) err "release archive missing the versioned Vapor Trail companion" ;;
        esac
    fi
    mkdir -p "$INSTALL_DIR"
    # Stage both verified binaries on the destination filesystem before publishing
    # either path. Rename keeps a running executable's original inode intact.
    stage_dir="$(mktemp -d "${INSTALL_DIR}/.vapor-install.XXXXXX")"
    cp "$extract_dir/vapor" "$stage_dir/vapor"
    if [ "$shared_runtime" = true ]; then
        ln "$stage_dir/vapor" "$stage_dir/vapord"
    else
        cp "$extract_dir/vapord" "$stage_dir/vapord"
    fi
    chmod 755 "$stage_dir/vapor" "$stage_dir/vapord"
    if [ -n "$trail_name" ]; then
        cp "$extract_dir/$trail_name" "$stage_dir/$trail_name"
        case "$trail_name" in
            *.pyz) chmod 644 "$stage_dir/$trail_name" ;;
            *) chmod 755 "$stage_dir/$trail_name" ;;
        esac
    fi
    if [ -f "$extract_dir/vapor-plugin-host" ]; then
        cp "$extract_dir/vapor-plugin-host" "$stage_dir/vapor-plugin-host"
        chmod 755 "$stage_dir/vapor-plugin-host"
    fi
    # All publishers lock the destination directory inode. Closing fd 9 releases
    # the kernel lock, including on interruption. No lockfile survives a crash.
    exec 9< "$INSTALL_DIR"
    if command -v flock >/dev/null 2>&1; then
        flock -x 9
    elif command -v perl >/dev/null 2>&1; then
        perl -e 'open(my $fd, "<&=9") or die $!; flock($fd, 2) or die $!'
    elif command -v python3 >/dev/null 2>&1; then
        python3 -c 'import fcntl; fcntl.flock(9, fcntl.LOCK_EX)'
    else
        err "install requires flock, Perl, or Python 3 to coordinate concurrent upgrades"
    fi
    for binary in vapor vapord vapor-plugin-host; do
        if [ -d "${INSTALL_DIR}/${binary}" ]; then
            err "install destination is a directory: ${INSTALL_DIR}/${binary}"
        fi
    done

    if [ -n "$trail_name" ] && [ -d "${INSTALL_DIR}/${trail_name}" ]; then
        err "install destination is a directory: ${INSTALL_DIR}/${trail_name}"
    fi

    mkdir "$stage_dir/previous"
    for name in vapor vapord vapor-plugin-host "$trail_name"; do
        [ -n "$name" ] && [ -f "$stage_dir/$name" ] || continue
        if [ -f "$INSTALL_DIR/$name" ] || [ -L "$INSTALL_DIR/$name" ]; then
            ln -P "$INSTALL_DIR/$name" "$stage_dir/previous/$name"
        elif [ -e "$INSTALL_DIR/$name" ]; then
            err "install destination must be a file: $INSTALL_DIR/$name"
        else
            : > "$stage_dir/previous/absent-$name"
        fi
    done
    publishing=true
    if [ -n "$trail_name" ]; then
        mv -f "$stage_dir/$trail_name" "$INSTALL_DIR/$trail_name"
    fi
    if [ -f "$stage_dir/vapor-plugin-host" ]; then
        mv -f "$stage_dir/vapor-plugin-host" "$INSTALL_DIR/vapor-plugin-host"
    fi
    mv -f "$stage_dir/vapor" "$INSTALL_DIR/vapor"
    mv -f "$stage_dir/vapord" "$INSTALL_DIR/vapord"
    publishing=false
    exec 9<&-

    log ""
    log "Installed vapor and vapord to ${INSTALL_DIR}"

    case ":${PATH}:" in
        *":${INSTALL_DIR}:"*)
            ;;
        *)
            log ""
            log "Add ${INSTALL_DIR} to your PATH:"
            log "  export PATH=\"${INSTALL_DIR}:\$PATH\""
            ;;
    esac

    log ""
    log "Next steps:"
    log "  1. Add your signed-in harnesses:  vapor harness import"
    log "  2. Open the live pool TUI:        vapor"
    log "  3. Start a session:               vapor claude  (or: vapor codex, vapor agy)"
}

# The installer tests load the functions above without installing anything.
if [ "${VAPOR_INSTALL_FUNCTIONS_ONLY:-}" != 1 ]; then
    main "$@"
fi
