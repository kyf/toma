#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

check_example() {
    local package="$1" name="$2" expected="$3" output
    output="$(cargo run --locked --quiet -p "$package" --example "$name")"
    printf '%s\n%s\n' "$name" "$output"
    [[ "$output" == *"$expected"* ]] || { echo "Unexpected output for $name" >&2; exit 1; }
}

check_example toma-grpc grpc-agent 'grpc output=ticket-7 steps=2 denied=7'
if command -v node >/dev/null && node -e 'process.exit(Number(process.versions.node.split(".")[0]) >= 20 ? 0 : 1)'; then
    node examples/grpc-interop/run.mjs
else
    echo 'Skipping gRPC cross-language check (requires Node.js 20+)' >&2
fi
if python3 -c 'import importlib.util as u; import sys; sys.exit(not all(u.find_spec(n) for n in ("grpc", "grpc_tools")))' ; then
    python3 examples/grpc-interop/run.py
else
    echo 'Skipping generated gRPC client (requires grpcio and grpcio-tools)' >&2
fi
check_example toma-server http-server '{"output":"ticket-7","steps":2}'
python3 examples/local-server/run.py
python3 examples/local-server/run.py --registry
check_example toma-server http-loopback 'loopback=2 denied=401 run=200 stopped=true'
check_example toma-server http-trace 'linked=true distinct_runs=true public_trace_header=false'
check_example toma-server http-write-recovery $'{"phase":"Completed"}\n{"phase":"Completed"}\norders=1'
check_example toma hello-agent '"Hello, Toma"'
check_example toma stream-agent 'accepted "Hello streaming Toma"'
check_example toma custom-tool '"days_inactive":16'
check_example toma order-lookup 'order=7 paid=true shipped=true steps=7 fixture_tokens=150'
check_example toma session-history 'total=98000 average=3062.5 lookups=1 chat_messages=4'
check_example toma plan-trace "plan=completed steps=14"
python3 scripts/check_trace.py
check_example toma fixed-workflow $'order-7 4 steps "route=review"\norder-8 4 steps "route=standard"'
check_example toma chatbot '"second -> third"'
check_example toma skill-agent 'ticket number'
check_example toma lesson-evidence 'Evaporation turns liquid into gas. [physics/v2/water]'
check_example toma multi-agent 'worker -> coordinator: ticket-42'
case "$(uname -s)" in
    Linux|Darwin|FreeBSD|OpenBSD|NetBSD) check_example toma-local unix-mailbox 'worker -> desk ticket-42' ;;
esac
check_example toma team-delegation 'review=accepted trace=accepted steps_left=0'
check_example toma-storage-sqlite stored-team 'duplicate=rejected steps_left=2 tokens_left=6 cost_left=24'
check_example toma session-handoff 'handoffs expert handled'
check_example toma-storage-sqlite lesson-memory 'corrected=2 deleted=3 stale_rejected=true'
check_example toma-storage-sqlite pinned-workflow '"verified ticket-7" steps=3 remaining=0'
check_example toma-storage-sqlite resumable-workflow 'resumed=3 steps=3 revision=7 answer="verified ticket-7"'
check_example toma-storage-sqlite reviewed-workflow $'WaitingApproval revision=5\napproved revision=6 feedback="Use the past tense here."'
check_example toma-storage-sqlite write-workflow $'Approved\nsteps=2 status="completed"'
check_example toma-storage-sqlite sleeping-instance '"second" Sleeping pairs=2 steps=2'
check_example toma-storage-sqlite resumable-loop 'steps=4 revision=9 result="resolved"'
check_example toma-storage-sqlite approved-loop $'Approved\nsteps=4 revision=12 answer="Follow-up created"'
check_example toma-storage-sqlite event-outbox 'sent=2 same_receipt=true pending=0 queued=0'
check_example toma-storage-sqlite event-batch 'pages=2 completed=2 failed=1 queued=0'
check_example toma-storage-sqlite event-worker 'processed=1 status=Completed revision=4'
check_example toma-storage-sqlite audit-archive 'complete=true expired=true remaining=0'
check_example toma-storage-sqlite model-budget $'reserved=2 tokens_left=0 cost_left=0\nactual_tokens=8 actual_cost=28 overdrawn=true'
check_example toma-storage-sqlite sales-assistant $'WaitingApproval\nCompleted order-1\nCompleted order-1'
check_example toma-http http-lookup $'sales {"state":"shipped"}\nguest denied'
check_example toma-mcp mcp-agent '"pong"'
check_example toma-mcp mcp-http 'mcp-http visible=1 output=ticket-7 guest=0 revoked=true stale=true'
python3 examples/mcp-http/run.py
check_example toma-storage-temporary coding-agent 'fix.patch revision=2 review=accepted cleaned=true'
check_example toma-wasmtime domain-eval 'domains-v1 passed=6/6'
check_example toma-wasmtime sandbox-agent '42'
check_example toma-wasmtime progressive-skills 'skill=returns eligible=true steps=10'
result="$(cargo run --locked --quiet -p toma-cli -- run examples/hello-agent/agent.toml hello)"
[[ "$result" == '"hello"' ]]
echo "CLI OK"
