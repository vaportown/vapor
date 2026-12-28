#!/bin/sh
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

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
# The glibc archive also loads the system's SQLite library.
SQLITE_LIBRARY=libsqlite3.so.0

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

# Prints MAJOR.MINOR from a version at the end of the first line of $1, which may carry
# more parts (a development glibc reports 2.40.9000), or nothing.
glibc_version() {
    printf '%s\n' "$1" | tr -d '\r' | \
        sed -n '1s/^.*[^0-9.]\([0-9]\{1,4\}\.[0-9]\{1,4\}\)\(\.[0-9]\{1,6\}\)*$/\1/p'
}

# True when the system has the SQLite library the glibc archive loads: from `ldconfig -p`
# output ($1) when there is any, otherwise by looking in the library folders named after it.
# Never runs the downloaded program to find out.
system_sqlite_present() {
    if [ -n "$1" ]; then
        printf '%s\n' "$1" | grep -q "^[[:space:]]*${SQLITE_LIBRARY} (.*x86-64"
        return
    fi
    shift
    for folder in "$@"; do
        [ -e "$folder/$SQLITE_LIBRARY" ] && return 0
    done
    return 1
}

# Choose the x86-64 Linux archive from the output of `getconf GNU_LIBC_VERSION` ($1) and
# of `ldd --version` ($2), either empty when the command is missing or fails, and whether
# the system SQLite library is present ($3: yes or no). Prints the target, a tab, "sure" or
# "unsure", a tab, and the reason. "unsure" means no C library was identified, so the glibc
# build may still run.
linux_x86_64_target() {
    glibc="$(glibc_version "$1")"
    if [ -z "$glibc" ]; then
        case "$2" in
            *musl*)
                printf '%s\t%s\t%s\n' "x86_64-unknown-linux-musl" sure "the C library is musl"
                return
                ;;
            "")
                printf '%s\t%s\t%s\n' "x86_64-unknown-linux-musl" unsure "neither getconf nor ldd reports the C library"
                return
                ;;
        esac
        glibc="$(glibc_version "$2")"
    fi
    if [ -z "$glibc" ]; then
        printf '%s\t%s\t%s\n' "x86_64-unknown-linux-musl" unsure "ldd reports no glibc version"
    elif ! version_at_least "$glibc" "$GLIBC_FLOOR"; then
        printf '%s\t%s\t%s\n' "x86_64-unknown-linux-musl" sure "glibc $glibc is older than the $GLIBC_FLOOR the glibc build needs"
    elif [ "$3" = no ]; then
        printf '%s\t%s\t%s\n' "x86_64-unknown-linux-musl" sure "glibc $glibc, but the system SQLite library is missing"
    else
        printf '%s\t%s\t%s\n' "x86_64-unknown-linux-gnu" sure "glibc $glibc meets the $GLIBC_FLOOR the glibc build needs"
    fi
}

# Prints the target, a tab, "sure" or "unsure", a tab, and the reason it was chosen.
detect_target() {
    os="$(uname -s)"
    arch="$(uname -m)"
    case "${os}/${arch}" in
        Darwin/arm64) fits="aarch64-apple-darwin" ;;
        Linux/x86_64) fits="x86_64-unknown-linux-gnu x86_64-unknown-linux-musl" ;;
        Linux/aarch64 | Linux/arm64) fits="aarch64-unknown-linux-musl" ;;
        *) err "unsupported platform: ${os}/${arch} (supported: Darwin/arm64, Linux/x86_64, Linux/aarch64)" ;;
    esac
    if [ -n "${VAPOR_TARGET:-}" ]; then
        case "$VAPOR_TARGET" in
            aarch64-apple-darwin | x86_64-unknown-linux-gnu | x86_64-unknown-linux-musl | aarch64-unknown-linux-musl) ;;
            *) err "unsupported VAPOR_TARGET: ${VAPOR_TARGET}" ;;
        esac
        case " $fits " in
            *" $VAPOR_TARGET "*) ;;
            *) err "VAPOR_TARGET=${VAPOR_TARGET} does not run on ${os}/${arch}; builds for this system: ${fits}" ;;
        esac
        printf '%s\t%s\t%s\n' "$VAPOR_TARGET" sure "VAPOR_TARGET is set"
        return
    fi

    case "${os}/${arch}" in
        Darwin/arm64)
            printf '%s\t%s\t%s\n' "aarch64-apple-darwin" sure "macOS on Apple silicon"
            ;;
        Linux/x86_64)
            # getconf is a compiled part of glibc; ldd is a bash script there, and musl's
            # ldd prints its version to stderr and exits with status 1.
            getconf_output="$(getconf GNU_LIBC_VERSION 2>/dev/null || true)"
            ldd_output=""
            if command -v ldd >/dev/null 2>&1; then
                ldd_output="$(ldd --version 2>&1 || true)"
            fi
            ldconfig_output=""
            for ldconfig in ldconfig /sbin/ldconfig /usr/sbin/ldconfig; do
                command -v "$ldconfig" >/dev/null 2>&1 || continue
                ldconfig_output="$("$ldconfig" -p 2>/dev/null || true)"
                break
            done
            sqlite=no
            if system_sqlite_present "$ldconfig_output" /lib/x86_64-linux-gnu /usr/lib/x86_64-linux-gnu \
                /lib64 /usr/lib64 /lib /usr/lib /usr/local/lib; then
                sqlite=yes
            fi
            linux_x86_64_target "$getconf_output" "$ldd_output" "$sqlite"
            ;;
        *)
            printf '%s\t%s\t%s\n' "aarch64-unknown-linux-musl" sure "the only ARM64 Linux build, static"
            ;;
    esac
}

# Downloads URL $1 to $2, trying three times: curl's own --retry skips a reset connection.
fetch() {
    url=$1
    output=$2
    shift 2
    attempt=1
    # Keep only the successful attempt's --write-out value. Even an HTTP
    # error can print an effective URL.
    until result="$(curl -fsSL --proto '=https' --proto-redir '=https' "$@" "$url" -o "$output")"; do
        [ "$attempt" -lt 3 ] || err "failed to download $url after 3 attempts"
        sleep "$attempt"
        attempt=$((attempt + 1))
    done
    printf '%s' "$result"
}

# Stops unless SHA256SUMS file $1 of release $2 is whole: not empty, ending in a newline,
# every line a lowercase SHA-256 digest, two spaces, and a file name, and no name twice.
check_sums() {
    damaged="SHA256SUMS for $2 is damaged; the download may be incomplete, so run the installer again"
    [ -s "$1" ] || err "$damaged (it is empty)"
    [ -z "$(tail -c 1 "$1")" ] || err "$damaged (its last line is cut off)"
    bad="$(grep -Evn '^[0-9a-f]{64}  [^ /]+$' "$1" | head -n 1 | cut -d: -f1)" || true
    [ -z "$bad" ] || err "$damaged (line $bad is not a digest and a file name)"
    twice="$(awk '{ print $2 }' "$1" | sort | uniq -d | head -n 1)"
    [ -z "$twice" ] || err "$damaged (it lists $twice more than once)"
}

# MAJOR.MINOR.PATCH with optional prerelease and build identifiers.
NUMBER='(0|[1-9][0-9]*)'
IDENTIFIERS='[A-Za-z0-9-]+([.][A-Za-z0-9-]+)*'
RELEASE_VERSION="^$NUMBER[.]$NUMBER[.]$NUMBER(-$IDENTIFIERS)?([+]$IDENTIFIERS)?$"

valid_version() {
    # Two matching lines in a health reply must not pass as one version.
    printf '%s\n' "$1" | LC_ALL=C awk -v pattern="$RELEASE_VERSION" 'NR != 1 || $0 !~ pattern { exit 1 }'
}

resolve_version() {
    tag="${VAPOR_VERSION:-}"
    if [ -z "$tag" ]; then
        latest_url="$(fetch "https://github.com/${REPO}/releases/latest" /dev/null \
            --max-time 30 -w '%{url_effective}')" || exit 1
        tag="${latest_url##*/}"
        case "$tag" in
            v*) ;;
            *) err "Could not determine the latest release tag. Try again later." ;;
        esac
    fi
    valid_version "${tag#v}" || err "Expected a release tag in the form vMAJOR.MINOR.PATCH."
    printf '%s\n' "$tag"
}

# Ask about the chosen tag, even when the person named it. Like vapor-update,
# compare versions without the leading v or build metadata.
check_withdrawal() {
    candidate="${version#v}"
    candidate="${candidate%%+*}"
    case "$target" in
        *-apple-darwin) platform=macos ;;
        *) platform=linux ;;
    esac
    query="product=vapor&version=$candidate&channel=stable&os=$platform&arch=${target%%-*}&install=script"
    # The tag is known. Ask only for withdrawals so the Worker need not query
    # GitHub's release API. Older Workers return the full reply parsed below.
    fetch "https://vapor.town/api/update/check?$query" "$tmpdir/check.json" --max-time 10 --max-filesize 65536 \
        -H 'Accept: application/vnd.vapor.withdrawals+json'

    # Minimal Linux images have awk but no JSON tool. Read the check response
    # (scalar fields, a latest object, and a blocked array). Stop on unfamiliar
    # syntax, including escaped names, so a withdrawal cannot go unnoticed.
    decision="$(LC_ALL=C awk -v wanted="$candidate" -v pattern="$RELEASE_VERSION" '
        function token(    t) {
            sub(/^[ \t\r\n]+/, "", body)
            if (!match(body, /^("[^"[:cntrl:]]*"|true|false|null|0|[1-9][0-9]*|[][{}:,])/)) exit 1
            t = substr(body, 1, RLENGTH)
            body = substr(body, RLENGTH + 1)
            return t
        }
        function withdrawals(    t, v) {
            if (seen || token() != "[") exit 1
            seen = 1
            t = token()
            if (t == "]") return
            while (1) {
                if (t !~ /^"/) exit 1
                v = substr(t, 2, length(t) - 2)
                sub(/^ +/, "", v)
                sub(/ +$/, "", v)
                sub(/^v/, "", v)
                sub(/\+.*/, "", v)
                if (v !~ pattern) exit 1
                if (v == wanted) blocked = 1
                t = token()
                if (t == "]") return
                if (t != ",") exit 1
                t = token()
            }
        }
        function fields(top,    key, t) {
            key = token()
            if (key == "}") return
            while (1) {
                if (key !~ /^"/ || token() != ":") exit 1
                if (top && key == "\"blocked\"") withdrawals()
                else {
                    t = token()
                    if (top && key == "\"latest\"" && t == "{") fields(0)
                    else if (t !~ /^("|true|false|null|[0-9])/) exit 1
                }
                t = token()
                if (t == "}") return
                if (t != ",") exit 1
                key = token()
            }
        }
        { body = body $0 "\n"; if (length(body) > 65537) exit 1 }
        END {
            if (index(body, "\\") || token() != "{") exit 1
            fields(1)
            if (!seen || body ~ /[^ \t\r\n]/) exit 1
            print blocked ? "withdrawn" : "clear"
        }
    ' "$tmpdir/check.json")" || err "Could not read the list of withdrawn releases from vapor.town. Try again later."
    [ "$decision" = clear ] || err "Vapor $candidate was withdrawn. Choose another release."
}

# Vapor's folder of kind $1 (".local/share" or ".config") with XDG variable $2, as vapord
# finds it: the folder under HOME, or on Linux the XDG folder when the HOME one does not exist.
vapor_folder() {
    old="$HOME/$1/vapor"
    eval "xdg=\${$2:-}"
    if [ "$(uname -s)" = Linux ] && [ ! -e "$old" ]; then
        case "$xdg" in
            /*) printf '%s\n' "$xdg/vapor"; return ;;
        esac
    fi
    printf '%s\n' "$old"
}

# Renames the link $1 over the link $2 even when $2 leads to a folder, which plain mv
# would move $1 into: GNU and BusyBox mv take -T, BSD mv takes -h.
replace_link() {
    mv -Tf "$1" "$2" 2>/dev/null || mv -hf "$1" "$2" 2>/dev/null || \
        perl -e 'rename($ARGV[0], $ARGV[1]) or die "$!\n"' "$1" "$2" 2>/dev/null || \
        python3 -c 'import os, sys; os.replace(sys.argv[1], sys.argv[2])' "$1" "$2" 2>/dev/null || \
        { rm -f "$2" && mv -f "$1" "$2"; }
}

# Takes an exclusive lock on descriptor $1, with flock, Perl, or Python 3. When another
# install or `vapor update` holds it, says so once and waits.
lock_fd() {
    if command -v flock >/dev/null 2>&1; then
        flock -n -x "$1" 2>/dev/null && return 0
        lock_waiting
        flock -x "$1"
    elif command -v perl >/dev/null 2>&1; then
        perl -e 'open(my $fd, "<&=", $ARGV[0]) or die $!; flock($fd, 6) or exit 1' "$1" 2>/dev/null && return 0
        lock_waiting
        perl -e 'open(my $fd, "<&=", $ARGV[0]) or die $!; flock($fd, 2) or die $!' "$1"
    elif command -v python3 >/dev/null 2>&1; then
        python3 -c 'import fcntl, sys; fcntl.flock(int(sys.argv[1]), fcntl.LOCK_EX | fcntl.LOCK_NB)' "$1" 2>/dev/null && return 0
        lock_waiting
        python3 -c 'import fcntl, sys; fcntl.flock(int(sys.argv[1]), fcntl.LOCK_EX)' "$1"
    else
        err "install requires flock, Perl, or Python 3 to coordinate concurrent upgrades"
    fi
}

lock_waiting() {
    [ "${lock_waited:-false}" = true ] || log "Waiting for another Vapor update to finish..."
    lock_waited=true
}

# Points `current` at the staged release (the `.current.<pid>` link made beside it).
publish_current() {
    # Set first: an interruption during the rename restores the earlier `current`, which
    # is right whether or not the rename happened.
    current_switched=true
    replace_link "$data_dir/.current.$$" "$data_dir/current"
}

# Writes the install receipt that `vapor update` reads: how, where, and what was installed.
write_receipt() {
    config_dir="$(vapor_folder .config XDG_CONFIG_HOME)"
    mkdir -p "$config_dir"
    receipt_tmp="$config_dir/.install.json.$$"
    json_dir="$(printf '%s' "$INSTALL_DIR" | sed 's/\\/\\\\/g; s/"/\\"/g')"
    printf '{\n  "install_method": "script",\n  "install_dir": "%s",\n  "version": "%s",\n  "target": "%s",\n  "installed_at": "%s",\n  "layout": "%s"\n}\n' \
        "$json_dir" "${version#v}" "$target" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$layout" > "$receipt_tmp"
    mv -f "$receipt_tmp" "$config_dir/install.json"
}

# The program that the system starts when the person logs in, if Vapor's service is installed.
service_program() {
    if [ "$(uname -s)" = Darwin ]; then
        sed -n '/<key>ProgramArguments</,/<\/string>/s/.*<string>\(.*\)<\/string>.*/\1/p' \
            "$HOME/Library/LaunchAgents/town.vapor.vapord.plist"
    else
        sed -n 's/^ExecStart="\([^"]*\)".*/\1/p' \
            "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/vapord.service"
    fi 2>/dev/null
}

# Says what becomes of the daemon after an update. A service from another install, such as a
# removed package, would never start this one.
report_daemon() {
    program="$(service_program)" || program=""
    if [ -n "$program" ] && ! [ "$program" -ef "$INSTALL_DIR/vapord" ]; then
        log ""
        log "Vapor's service starts another copy, ${program}."
        log "To start this one instead, run \`vapor daemon install\`."
        return
    fi
    health="$(curl -fsS --max-time 2 --max-filesize 65536 http://127.0.0.1:7845/v1/health 2>/dev/null)" || return 0
    running="$(printf '%s\n' "$health" | LC_ALL=C sed -n 's/.*"version" *: *"\([^"]*\)".*/\1/p')" || return 0
    [ "$running" != "${version#v}" ] && valid_version "$running" || return 0
    log ""
    log "Vapor's service will start ${version#v} automatically. Your sessions keep running."
}

# Says one thing to do next. With --open, Vapor opens by itself.
next_step() {
    run=vapor
    found="$(command -v vapor)" || found=""
    if ! [ "$found" -ef "$INSTALL_DIR/vapor" ]; then
        # Both lines are pasted into a shell. Keep the folder literal, including apostrophes.
        quoted=$(printf '%s\n' "$INSTALL_DIR" | sed "s/'/'\\\\''/g")
        run="'${quoted}/vapor'"
        log ""
        if [ -n "$found" ]; then
            log "Your shell finds another copy first, ${found}."
        else
            log "Your shell doesn't look for programs in that folder."
        fi
        log "To run this one as \`vapor\`, add this line to your shell's profile:"
        log "  export PATH='${quoted}':\"\$PATH\""
    fi
    [ "${1:-}" != --open ] || return 0
    log ""
    log "Next, run:"
    log "  ${run}"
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

install_vapor() {
    need_cmd curl
    need_cmd tar
    need_cmd awk
    need_cmd mktemp

    tab="$(printf '\t')"
    choice="$(detect_target)"
    target="${choice%%"$tab"*}"
    choice="${choice#*"$tab"}"
    certainty="${choice%%"$tab"*}"
    reason="${choice#*"$tab"}"
    version="$(resolve_version)"
    archive="vapor-${version}-${target}.tar.gz"
    base_url="https://github.com/${REPO}/releases/download/${version}"

    tmpdir="$(mktemp -d)"
    stage_dir=""
    version_stage=""
    data_dir=""
    layout=plain
    current_switched=false
    previous_current=""
    trail_name=""
    publishing=false
    cleanup() {
        status=$?
        trap - EXIT
        trap '' HUP INT TERM
        restore_failed=false
        if [ "$publishing" = true ]; then
            # The destination lock is still held. A staged file disappears only
            # after its atomic rename. Restore exactly the names already published,
            # and `current` as it was.
            if [ "$current_switched" = true ]; then
                if [ -n "$previous_current" ]; then
                    ln -s "$previous_current" "$data_dir/.current.restore.$$" && \
                        replace_link "$data_dir/.current.restore.$$" "$data_dir/current" || restore_failed=true
                else
                    rm -f "$data_dir/current" || restore_failed=true
                fi
            fi
            for name in vapord vapor vapor-plugin-host "$trail_name"; do
                # Staged entries are links, which may lead nowhere yet.
                [ -n "$name" ] && [ ! -e "$stage_dir/$name" ] && [ ! -L "$stage_dir/$name" ] || continue
                if [ -e "$stage_dir/previous/$name" ] || [ -L "$stage_dir/previous/$name" ]; then
                    mv -f "$stage_dir/previous/$name" "$INSTALL_DIR/$name" || restore_failed=true
                elif [ -f "$stage_dir/previous/absent-$name" ]; then
                    rm -f "$INSTALL_DIR/$name" || restore_failed=true
                fi
            done
        fi
        if [ "$restore_failed" = true ]; then
            printf '%s\n' "Vapor saved your files in $stage_dir/previous. Retry the installer." >&2
            status=1
        elif [ -n "$stage_dir" ]; then
            # This private directory was created by this invocation on the destination filesystem.
            rm -rf "$stage_dir"
        fi
        [ -z "$version_stage" ] || rm -rf "$version_stage"
        [ -z "${data_dir:-}" ] || rm -f "$data_dir/.current.$$" "$data_dir/.current.restore.$$"
        rm -rf "$tmpdir"
        exit "$status"
    }
    trap cleanup EXIT
    trap 'exit 1' HUP INT TERM

    check_withdrawal
    log "Installing vapor ${version} for ${target}: ${reason} (set VAPOR_TARGET to choose another build)..."
    # SHA256SUMS says which archives the release carries; a failed download never
    # changes the choice.
    fetch "${base_url}/SHA256SUMS" "${tmpdir}/SHA256SUMS"
    check_sums "${tmpdir}/SHA256SUMS" "$version"
    expected="$(awk -v name="$archive" '$2 == name { print $1; exit }' "${tmpdir}/SHA256SUMS")"
    if [ -z "$expected" ] && [ "$target" = x86_64-unknown-linux-musl ] && [ -z "${VAPOR_TARGET:-}" ]; then
        # Releases without the static archive publish only the glibc build for x86-64.
        if [ "$certainty" = sure ]; then
            hint=""
            case "$reason" in
                *SQLite*) hint=" Or install the system's SQLite runtime library (${SQLITE_LIBRARY}) and run the installer again." ;;
            esac
            err "release ${version} has no build for this system (${reason}). A later release may have one: set VAPOR_VERSION to its tag (releases are listed at https://github.com/${REPO}/releases), or set VAPOR_TARGET=x86_64-unknown-linux-gnu to install this release's glibc build anyway, which may not start here.${hint}"
        fi
        target=x86_64-unknown-linux-gnu
        archive="vapor-${version}-${target}.tar.gz"
        expected="$(awk -v name="$archive" '$2 == name { print $1; exit }' "${tmpdir}/SHA256SUMS")"
        log "Release ${version} has no static x86-64 archive; installing ${target}, which needs glibc ${GLIBC_FLOOR} or later..."
    fi
    if [ -z "$expected" ]; then
        err "release ${version} has no ${archive} (not in its SHA256SUMS)"
    fi
    fetch "${base_url}/${archive}" "${tmpdir}/${archive}"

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
    # Each release lives in its own folder, `current` names the one in use, and the
    # commands in INSTALL_DIR are links through `current`, so an upgrade switches every
    # program in one rename and `vapor update` can roll back to a kept release. As root,
    # or with INSTALL_DIR outside HOME, the commands stay plain files: a shared folder
    # never links into one person's home folder.
    layout=linked
    install_abs="$(cd "$INSTALL_DIR" && pwd -P)"
    home_abs="$(cd "$HOME" 2>/dev/null && pwd -P)" || home_abs=""
    case "$install_abs/" in
        "$home_abs"/*) [ -n "$home_abs" ] && [ "$home_abs" != / ] || layout=plain ;;
        *) layout=plain ;;
    esac
    [ "$(id -u)" != 0 ] || layout=plain
    # Stage the verified programs on the destination filesystems before publishing any
    # path. Rename keeps a running executable's original inode intact.
    stage_dir="$(mktemp -d "${INSTALL_DIR}/.vapor-install.XXXXXX")"
    if [ "$layout" = linked ]; then
        data_dir="$(vapor_folder .local/share XDG_DATA_HOME)"
        versions_dir="$data_dir/versions"
        mkdir -p "$versions_dir"
        version_stage="$(mktemp -d "${versions_dir}/.vapor-install.XXXXXX")"
        programs="$version_stage"
    else
        programs="$stage_dir"
    fi
    cp "$extract_dir/vapor" "$programs/vapor"
    if [ "$shared_runtime" = true ]; then
        ln "$programs/vapor" "$programs/vapord"
    else
        cp "$extract_dir/vapord" "$programs/vapord"
    fi
    chmod 755 "$programs/vapor" "$programs/vapord"
    if [ -n "$trail_name" ]; then
        cp "$extract_dir/$trail_name" "$programs/$trail_name"
        case "$trail_name" in
            *.pyz) chmod 644 "$programs/$trail_name" ;;
            *) chmod 755 "$programs/$trail_name" ;;
        esac
    fi
    if [ -f "$extract_dir/vapor-plugin-host" ]; then
        cp "$extract_dir/vapor-plugin-host" "$programs/vapor-plugin-host"
        chmod 755 "$programs/vapor-plugin-host"
    fi
    names=""
    for name in vapor vapord vapor-plugin-host "$trail_name"; do
        [ -n "$name" ] && [ -f "$programs/$name" ] || continue
        names="$names $name"
        [ "$layout" = plain ] || ln -s "$data_dir/current/$name" "$stage_dir/$name"
    done
    # All publishers lock the destination directory inode, and linked installs also lock
    # the data folder's .update.lock, which `vapor update` takes too. Closing the
    # descriptors releases the kernel locks, including on interruption.
    exec 9< "$INSTALL_DIR"
    lock_fd 9
    if [ "$layout" = linked ]; then
        exec 8>> "$data_dir/.update.lock"
        lock_fd 8
    fi
    for name in $names; do
        if [ -d "${INSTALL_DIR}/${name}" ]; then
            err "install destination is a directory: ${INSTALL_DIR}/${name}"
        fi
    done

    mkdir "$stage_dir/previous"
    for name in $names; do
        if [ -f "$INSTALL_DIR/$name" ] || [ -L "$INSTALL_DIR/$name" ]; then
            # A link is copied as a link (BusyBox ln has no -P); a file is hard-linked.
            if [ -L "$INSTALL_DIR/$name" ]; then
                ln -s "$(readlink "$INSTALL_DIR/$name")" "$stage_dir/previous/$name"
            else
                ln "$INSTALL_DIR/$name" "$stage_dir/previous/$name"
            fi
        elif [ -e "$INSTALL_DIR/$name" ]; then
            err "install destination must be a file: $INSTALL_DIR/$name"
        else
            : > "$stage_dir/previous/absent-$name"
        fi
    done
    if [ "$layout" = linked ]; then
        # A new folder for every install: a reinstall of a version gets its own name, so
        # no folder `current` may name is ever moved or removed here.
        release_name="${version#v}"
        [ ! -e "$versions_dir/$release_name" ] || release_name="${version#v}+r$(date +%s)p$$"
        mv "$version_stage" "$versions_dir/$release_name"
        version_stage=""
        previous_current="$(readlink "$data_dir/current" 2>/dev/null || true)"
        publishing=true
        ln -s "versions/$release_name" "$data_dir/.current.$$"
        # Renaming `current` is the switch. Links through an earlier `current` go first,
        # so every program changes in that one rename; a first install or a plain-file
        # one gets `current` first, so each link it publishes leads to a whole release.
        [ -n "$previous_current" ] || publish_current
    else
        publishing=true
    fi
    for name in $names; do
        [ "$name" = vapor ] || [ "$name" = vapord ] || mv -f "$stage_dir/$name" "$INSTALL_DIR/$name"
    done
    mv -f "$stage_dir/vapor" "$INSTALL_DIR/vapor"
    mv -f "$stage_dir/vapord" "$INSTALL_DIR/vapord"
    [ "$layout" = plain ] || [ -z "$previous_current" ] || publish_current
    publishing=false
    if [ "$layout" = linked ]; then
        # A companion an earlier release had and this one does not.
        for link in "$INSTALL_DIR"/vapor-trail-*; do
            [ -L "$link" ] || continue
            case " $names " in *" ${link##*/} "*) continue ;; esac
            [ "$(readlink "$link")" = "$data_dir/current/${link##*/}" ] && rm -f "$link"
        done
    fi
    # The receipt is written before the locks are released, so the next update reads
    # the install this one made.
    write_receipt
    exec 9<&-
    [ "$layout" = plain ] || exec 8>&-

    log ""
    log "Installed Vapor ${version#v} in ${INSTALL_DIR}."
    report_daemon
    next_step "${1:-}"
}

main() {
    if [ "$#" -eq 0 ]; then
        install_vapor
        return
    fi
    [ "$#" -eq 1 ] && [ "$1" = --open ] || err "Run the installer with --open or without options."
    [ -t 0 ] && [ -t 1 ] || err "Opening Vapor requires a terminal. Omit --open to install without starting Vapor."

    # Finish the installer's EXIT trap before the TUI takes over the terminal.
    (install_vapor --open)
    PATH="$INSTALL_DIR:$PATH" exec "$INSTALL_DIR/vapor"
}

# The installer tests load the functions above from a copy without this last line.
main "$@"
