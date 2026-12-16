#!/bin/sh
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# A throttled registry must not consume the container job's deadline before
# an available mirror gets a turn. No registry, container or real delay here.
set -eu
folder=$(mktemp -d)
trap 'rm -rf "$folder"' EXIT
tool=$(dirname "$0")/pull-image.sh
cat > "$folder/docker" <<'EOF'
#!/bin/sh
[ "$1" = pull ] && [ "$2" = --quiet ] && [ "$3" = "$source" ]
EOF
cat > "$folder/sleep" <<'EOF'
#!/bin/sh
echo "$1" >> "$delay"
EOF
chmod 700 "$folder/docker" "$folder/sleep"
try_pull_image() {
  PATH=$folder source=$1 delay=$folder/log /bin/sh "$tool" "$2" 2>/dev/null
}
digest=sha256:b000e69a50ff940390233025e7a337fb8469b509e2334fa4d018ac30f3e18cdb
reference=ubuntu:22.04@$digest
for image in "$reference" "mirror.gcr.io/library/ubuntu@$digest" "public.ecr.aws/docker/library/ubuntu@$digest"; do
  test "$(try_pull_image "$image" "$reference")" = "$image"
  test ! -e "$folder/log"
done
if try_pull_image ubuntu:latest ubuntu:latest || try_pull_image absent "$reference"; then
  echo 'Unexpected image selected' >&2
  exit 1
fi
test "$(awk '{total += $1} END {print total}' "$folder/log")" -le 6
