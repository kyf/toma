#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
# Only the audited fixture and local system runtimes are placed in the guest.
image="$(/usr/bin/python3 -I scripts/container_image.py | /usr/bin/docker import -)"
[[ "$image" =~ ^sha256:[a-f0-9]{64}$ ]]
trap '/usr/bin/docker image rm "$image" >/dev/null' EXIT
export TOMA_TEST_IMAGE="$image" TOMA_HOST_ONLY=not-for-the-guest
cargo run --locked --quiet -p toma-docker --example docker-check
