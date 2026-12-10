#!/bin/sh
# Copyright 2026 XTE Industries LLC
# SPDX-License-Identifier: FSL-1.1-MIT

# Pull a Docker Hub image pinned by digest and print the reference that worked.
# Tries Docker Hub three times, then two public mirrors of the same images. A digest names
# exact bytes, so an image from a mirror is the same image. Fails if every source fails.
# Usage: pull-image.sh NAME:TAG@sha256:DIGEST
set -eu
image=${1:?image reference with a digest required}
case $image in *@sha256:*) ;; *) echo "pull-image.sh: $image is not pinned by digest" >&2; exit 2 ;; esac
name=${image%%:*}
digest=${image#*@}
for attempt in 1 2 3; do
  if docker pull --quiet "$image" > /dev/null; then
    echo "$image"
    exit 0
  fi
  echo "pull-image.sh: Docker Hub attempt $attempt failed for $image" >&2
  sleep $((attempt * 10))
done
for mirror in mirror.gcr.io/library public.ecr.aws/docker/library; do
  reference="$mirror/$name@$digest"
  if docker pull --quiet "$reference" > /dev/null; then
    echo "pull-image.sh: pulled $image from $mirror" >&2
    echo "$reference"
    exit 0
  fi
done
echo "pull-image.sh: could not pull $image from Docker Hub or a mirror" >&2
exit 1
