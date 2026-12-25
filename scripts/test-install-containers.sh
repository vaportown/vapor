#!/bin/sh
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Install a release with scripts/install.sh inside containers of several Linux systems, then
# run the installed programs and have the CLI talk to the daemon it started.
# Each image is pinned by the digest of its multi-architecture index. Containers have no
# network and a read-only root; a stand-in curl serves the archives and SHA256SUMS from a
# read-only folder, so the installer runs unchanged and picks its own target.
# Usage: test-install-containers.sh GLIBC_ARCHIVE STATIC_ARCHIVE
set -eu
glibc_archive=${1:?x86_64-unknown-linux-gnu release archive required}
static_archive=${2:?x86_64-unknown-linux-musl release archive required}
here=$(cd "$(dirname "$0")" && pwd)
name=$(basename "$static_archive")
tag=${name#vapor-}
tag=${tag%%-*}
release=$(mktemp -d)
tools=$(mktemp -d)
built=""
trap 'rm -rf "$release" "$tools"; [ -z "$built" ] || docker image rm --force "$built" > /dev/null 2>&1 || true' EXIT
cp "$glibc_archive" "$static_archive" "$release/"
(cd "$release" && sha256sum "$(basename "$glibc_archive")" "$name" > SHA256SUMS)
cp "$here/install.sh" "$tools/install.sh"
cat > "$tools/curl" <<'CURL'
#!/bin/sh
# Serves release files from /release by name; any other request fails as offline.
out=""
url=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        -o) out="$2"; shift ;;
        https://*) url="$1" ;;
    esac
    shift
done
case "$url" in
    https://vapor.town/api/update/check\?*) printf '%s\n' '{"blocked":[]}' > "$out"; exit 0 ;;
esac
[ -n "$url" ] && [ -n "$out" ] && [ -f "/release/${url##*/}" ] || exit 22
cp "/release/${url##*/}" "$out"
CURL
# The containers run as an unprivileged user, who must be able to read both folders.
chmod 755 "$release" "$tools" "$tools/curl" "$tools/install.sh"
chmod 644 "$release"/*

# Ubuntu 22.04 (glibc 2.35), the oldest Ubuntu LTS in standard support, Debian 12 (2.36), and
# AlmaLinux 9 (2.34, built from RHEL 9's sources) are older than the 2.39 the glibc build
# needs, and Alpine uses musl: all four must get the static build. Ubuntu 24.04 (2.39)
# gets the static build as it comes, without the SQLite library the glibc build loads, and
# the glibc build once that library is added (+sqlite).
cases="
ubuntu:22.04@sha256:b000e69a50ff940390233025e7a337fb8469b509e2334fa4d018ac30f3e18cdb=x86_64-unknown-linux-musl
debian:12-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e=x86_64-unknown-linux-musl
almalinux:9@sha256:02df05719ef287ebd0df0a1eedb9172a00bd70703aed7b25660e426b8e0d6047=x86_64-unknown-linux-musl
alpine:3.25@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc=x86_64-unknown-linux-musl
ubuntu:24.04@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391=x86_64-unknown-linux-musl
ubuntu:24.04@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391+sqlite=x86_64-unknown-linux-gnu
alpine:3.25@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc+linked=x86_64-unknown-linux-musl
debian:12-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e+linked=x86_64-unknown-linux-musl
"
# The cases above install into /tmp/bin, outside HOME, so they get plain files. A +linked
# case installs into ~/.local/bin as the same unprivileged user, which gets the release
# folders and the `current` link, then installs again so `current` is swapped: BusyBox on
# Alpine and coreutils on Debian each take their own way to rename a link over a link.
for case in $cases; do
  image=${case%=*}
  expected=${case##*=}
  echo "== $image"
  add_sqlite=false
  bin=/tmp/bin
  case $image in *+sqlite) add_sqlite=true; image=${image%+sqlite} ;; esac
  case $image in *+linked) bin=/tmp/u/.local/bin; image=${image%+linked} ;; esac
  reference=$(sh "$here/pull-image.sh" "$image")
  if [ "$add_sqlite" = true ]; then
    # The glibc build loads the system's SQLite library, which the base image lacks.
    built="vapor-install-test-sqlite:$$"
    for attempt in 1 2 3; do
      printf 'FROM %s\nRUN apt-get update && apt-get install -y --no-install-recommends libsqlite3-0 && rm -rf /var/lib/apt/lists/*\n' \
        "$reference" | docker build --quiet --tag "$built" - > /dev/null && break
      [ "$attempt" -lt 3 ] || { echo "could not add SQLite to $image" >&2; exit 1; }
      sleep $((attempt * 10))
    done
    reference=$built
  fi
  docker run --rm --network none --read-only --tmpfs /tmp:exec \
    --user 65534:65534 --cap-drop ALL --security-opt no-new-privileges \
    --env HOME=/tmp/u --env VAPOR_VERSION="$tag" --env VAPOR_INSTALL_DIR="$bin" --env BIN="$bin" \
    --env EXPECTED="$expected" --env TAG="$tag" \
    --volume "$release:/release:ro" --volume "$tools:/tools:ro" "$reference" /bin/sh -eu -c '
      if [ -e /etc/alpine-release ]; then
        echo "C library: musl, Alpine $(cat /etc/alpine-release)"
      else
        echo "C library: $(getconf GNU_LIBC_VERSION)"
      fi
      mkdir -p /tmp/u
      PATH="/tools:$PATH" sh /tools/install.sh > /tmp/install.log 2>&1 || { cat /tmp/install.log; exit 1; }
      grep "^Installing vapor" /tmp/install.log
      grep -q "^Installing vapor $TAG for $EXPECTED: " /tmp/install.log
      if [ "$BIN" = /tmp/bin ]; then
        [ -f /tmp/bin/vapor ] || { echo "plain layout: /tmp/bin/vapor is not a file"; exit 1; }
        if [ -L /tmp/bin/vapor ]; then echo "plain layout: /tmp/bin/vapor is a link"; exit 1; fi
        grep -q "\"layout\": \"plain\"" /tmp/u/.config/vapor/install.json || {
          echo "plain layout: receipt does not say plain"; exit 1; }
      else
        data=/tmp/u/.local/share/vapor
        [ "$(readlink "$BIN/vapor")" = "$data/current/vapor" ] || {
          echo "linked layout: $BIN/vapor does not lead through current"; exit 1; }
        first=$(readlink "$data/current")
        [ "$first" = "versions/${TAG#v}" ] || { echo "linked layout: current is $first"; exit 1; }
        grep -q "\"layout\": \"linked\"" /tmp/u/.config/vapor/install.json || {
          echo "linked layout: receipt does not say linked"; exit 1; }
        # Installing the same release again makes a new folder and swaps `current` to it.
        PATH="/tools:$PATH" sh /tools/install.sh > /tmp/install.log 2>&1 || { cat /tmp/install.log; exit 1; }
        second=$(readlink "$data/current")
        [ "$second" != "$first" ] || { echo "linked layout: a reinstall did not swap current"; exit 1; }
        [ -d "$data/$second" ] || { echo "linked layout: $second is missing"; exit 1; }
        [ -d "$data/$first" ] || { echo "linked layout: $first was removed"; exit 1; }
        if ls -A "$data" | grep -q "^\.current\."; then echo "linked layout: stale .current link"; exit 1; fi
        echo "linked layout: current $first -> $second"
      fi
      cd /tmp
      test "$($BIN/vapor --version)" = "vapor ${TAG#v}"
      test "$($BIN/vapord --version)" = "vapord ${TAG#v}"
      echo "vapor --version and vapord --version: ${TAG#v}"
      echo "vapor trail --version: $($BIN/vapor trail --version)"
      $BIN/vapor trail --db /tmp/trail.sqlite3 baseline > /dev/null
      $BIN/vapord --socket /tmp/vapor.sock --state /tmp/pool.json \
        --probe-interval-secs 0 2> /tmp/vapord.log &
      daemon=$!
      for _ in $(seq 50); do
        [ -S /tmp/vapor.sock ] && break
        sleep 0.2
      done
      # The CLI connects to the daemon through its socket and reads its health.
      status=$(VAPOR_DAEMON_URL=unix:///tmp/vapor.sock $BIN/vapor daemon status 2>&1) || true
      kill "$daemon" 2> /dev/null || true
      echo "vapor daemon status: $(printf "%s\n" "$status" | grep "^HTTP /v1/health:" || true)"
      printf "%s\n" "$status" | grep -q "^HTTP /v1/health: .*(vapord ${TAG#v})$" || {
        printf "%s\n" "$status"; cat /tmp/vapord.log; exit 1; }
    '
  if [ -n "$built" ]; then
    docker image rm --force "$built" > /dev/null
    built=""
  fi
done
