#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
case "${1:-}" in
    "") mode=--all ;;
    --live) mode=--live ;;
    *) echo 'Only --live is accepted' >&2; exit 2 ;;
esac
# Only the audited fixture and local system runtimes are placed in the guest.
image="$(/usr/bin/python3 -I scripts/container_image.py | /usr/bin/docker import -)"
[[ "$image" =~ ^sha256:[a-f0-9]{64}$ ]]
trap '/usr/bin/docker image rm "$image" >/dev/null' EXIT
export TOMA_TEST_IMAGE="$image" TOMA_HOST_ONLY=not-for-the-guest
# Preflight only the synthetic guest. Never print daemon config or application data.
docker info --format '{{json .}}' | python3 -c '
import sys,json
info=json.load(sys.stdin)
for field in ("OSType","CgroupVersion","MemoryLimit","SwapLimit","PidsLimit","CpuCfsQuota","CpuCfsPeriod"):
    print(field, info.get(field))
print("seccomp",any(s.startswith("name=seccomp") for s in info.get("SecurityOptions",[])))
'
docker image inspect --format 'volumes={{json .Config.Volumes}}' "$image"
echo '{"probe":"limits"}' | docker run --pull=never --rm -i --read-only --network=none \
    --user=65534:65534 --cap-drop=ALL --security-opt=no-new-privileges --ipc=none \
    --cgroupns=private --no-healthcheck --log-driver=none \
    --tmpfs=/tmp:rw,nosuid,nodev,noexec,size=16m,mode=1777 --workdir=/tmp \
    --ulimit=core=0:0 --ulimit=nofile=128:128 --memory=268435456 --memory-swap=268435456 \
    --cpu-period=10000 --cpu-quota=5000 --pids-limit=16 --entrypoint=/usr/bin/timeout \
    "$image" --signal=KILL 15 /opt/toma/entry
cargo run --locked --quiet -p toma-docker --example docker-check
cargo run --locked --quiet -p toma-business-acceptance -- "$mode"
