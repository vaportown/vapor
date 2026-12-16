#!/bin/sh
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Pull a Docker Hub image pinned by digest and print the reference that worked.
# Try both public mirrors before sleeping. A digest names
# exact bytes, so an image from a mirror is the same image. Fails if every source fails.
# Usage: pull-image.sh NAME:TAG@sha256:DIGEST
set -eu
image=${1:?image reference with a digest required}
case $image in *@sha256:*) ;; *) echo "pull-image.sh: $image is not pinned by digest" >&2; exit 2 ;; esac
name=${image%%:*}
digest=${image#*@}
for attempt in 1 2 3; do
  for reference in "$image" "mirror.gcr.io/library/$name@$digest" "public.ecr.aws/docker/library/$name@$digest"; do
    if docker pull --quiet "$reference" > /dev/null; then
      echo "$reference"
      exit 0
    fi
    echo "pull-image.sh: attempt $attempt failed for $reference" >&2
  done
  if [ "$attempt" -lt 3 ]; then
    sleep $((attempt * 2))
  fi
done
echo "pull-image.sh: could not pull $image from Docker Hub or a mirror" >&2
exit 1
