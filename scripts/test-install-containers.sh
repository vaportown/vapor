#!/bin/sh
# Install a release archive with scripts/install.sh inside containers of older glibc
# distributions and of Alpine, then run the installed programs.
# Each image is pinned by the digest of its multi-architecture index. Containers have no
# network and a read-only root; a stand-in curl serves the archive and SHA256SUMS from a
# read-only folder, so the installer runs unchanged and picks its own target.
# Usage: test-install-containers.sh ARCHIVE EXPECTED_TARGET
set -eu
archive=${1:?release archive required}
expected=${2:?target the installer should choose required}
here=$(cd "$(dirname "$0")" && pwd)
name=$(basename "$archive")
tag=${name#vapor-}
tag=${tag%%-*}
release=$(mktemp -d)
tools=$(mktemp -d)
trap 'rm -rf "$release" "$tools"' EXIT
cp "$archive" "$release/"
(cd "$release" && sha256sum "$name" > SHA256SUMS)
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
[ -n "$url" ] && [ -n "$out" ] && [ -f "/release/${url##*/}" ] || exit 22
cp "/release/${url##*/}" "$out"
CURL
# The containers run as an unprivileged user, who must be able to read both folders.
chmod 755 "$release" "$tools" "$tools/curl" "$tools/install.sh"
chmod 644 "$release"/*

# Ubuntu 22.04 (glibc 2.35) is the oldest Ubuntu LTS in standard support and Debian 12 has
# glibc 2.36; both are older than the 2.39 the glibc build needs. Alpine uses musl.
images="
ubuntu:22.04@sha256:b000e69a50ff940390233025e7a337fb8469b509e2334fa4d018ac30f3e18cdb
debian:12-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
alpine:3.25@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc
"
for image in $images; do
  reference=$(sh "$here/pull-image.sh" "$image")
  echo "== $image"
  docker run --rm --network none --read-only --tmpfs /tmp:exec \
    --user 65534:65534 --cap-drop ALL --security-opt no-new-privileges \
    --env HOME=/tmp/home --env VAPOR_VERSION="$tag" --env VAPOR_INSTALL_DIR=/tmp/bin \
    --env EXPECTED="$expected" --env TAG="$tag" \
    --volume "$release:/release:ro" --volume "$tools:/tools:ro" "$reference" /bin/sh -eu -c '
      if [ -e /etc/alpine-release ]; then
        echo "C library: musl, Alpine $(cat /etc/alpine-release)"
      else
        echo "C library: $(getconf GNU_LIBC_VERSION)"
      fi
      mkdir -p /tmp/home /tmp/plugins
      PATH="/tools:$PATH" sh /tools/install.sh > /tmp/install.log 2>&1 || { cat /tmp/install.log; exit 1; }
      grep "^Installing vapor" /tmp/install.log
      grep -q "^Installing vapor $TAG for $EXPECTED: " /tmp/install.log
      test "$(/tmp/bin/vapor --version)" = "vapor ${TAG#v}"
      test "$(/tmp/bin/vapord --version)" = "vapord ${TAG#v}"
      echo "vapor --version and vapord --version: ${TAG#v}"
      echo "vapor trail --version: $(/tmp/bin/vapor trail --version)"
      /tmp/bin/vapor trail --db /tmp/trail.sqlite3 baseline > /dev/null
      /tmp/bin/vapord --socket /tmp/vapor.sock --state /tmp/pool.json --plugins-dir /tmp/plugins \
        --probe-interval-secs 0 2> /tmp/vapord.log &
      daemon=$!
      for _ in $(seq 50); do
        grep -q "listening on unix://" /tmp/vapord.log && break
        sleep 0.2
      done
      kill "$daemon" 2> /dev/null || true
      grep "listening on unix://" /tmp/vapord.log || { cat /tmp/vapord.log; exit 1; }
    '
done
