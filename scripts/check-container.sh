#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
case "${1:-}" in
    "") mode=--all ;;
    --live) mode=--live ;;
    *) echo 'Only --live is accepted' >&2; exit 2 ;;
esac
local_engine() {
    env -i HOME=/nonexistent PATH=/usr/bin:/bin /usr/bin/docker \
        --config /nonexistent --host unix:///var/run/docker.sock "$@"
}
# Only the audited fixture and local system runtimes are placed in the guest.
image="$(/usr/bin/python3 -I scripts/container_image.py | local_engine import -)"
[[ "$image" =~ ^sha256:[a-f0-9]{64}$ ]]
trap 'local_engine image rm "$image" >/dev/null' EXIT
export TOMA_TEST_IMAGE="$image" TOMA_HOST_ONLY=not-for-the-guest
# Only the self-test opts into sandbox metadata. Never send host log filters into the guest.
TOMA_LOG="${TOMA_LOG:-sandbox=debug}" cargo run --locked --quiet -p toma-docker --example docker-check
cargo run --locked --quiet -p toma-business-acceptance -- "$mode"
