"""Trusted fixed peer used only by the Rust pipe tests."""
import json
import sys


def read():
    line = sys.stdin.buffer.readline()
    if not line.endswith(b"\n"):
        raise ValueError("incomplete frame")
    if any(value in line for value in (b"private-tenant", b"private-user", b"private-session")):
        raise ValueError("unexpected host scope on wire")
    return json.loads(line)


def reply(request, result):
    message = {"jsonrpc": "2.0", "id": request["id"], "result": result}
    wire = json.dumps(message, ensure_ascii=False).encode() + b"\n"
    sys.stdout.buffer.write(wire)
    sys.stdout.buffer.flush()


def main(mode):
    request = read()
    if request["method"] != "tools/list":
        return 10
    meta = request["params"]["_meta"]
    if meta["io.modelcontextprotocol/protocolVersion"] != "2026-07-28":
        return 11
    if mode == "truncated":
        sys.stdout.buffer.write(b'{"jsonrpc":"2.0","id":')
        return 23
    if mode == "exit":
        return 24
    reply(request, {
        "resultType": "complete",
        "tools": [{"name": "echo", "inputSchema": {
            "type": "object", "required": ["text"],
            "properties": {"text": {"type": "string"}}, "additionalProperties": False,
        }}],
    })
    call = read()
    if (call["method"] != "tools/call" or call["id"] == request["id"]
            or call["params"]["name"] != "echo"
            or call["params"]["arguments"] != {"text": "工单\n七"}):
        return 12
    if mode == "cancel":
        # A test-only signal on a separate pipe, never mixed with JSON-RPC.
        sys.stderr.buffer.write(b"R")
        sys.stderr.buffer.flush()
        if read() != {"jsonrpc": "2.0", "method": "notifications/cancelled",
                      "params": {"requestId": call["id"]}}:
            return 13
    elif mode == "echo":
        reply(call, {"resultType": "complete",
                     "content": [{"type": "text", "text": "收到工单\n七"}]})
    else:
        return 14
    # The owner must close the old channel. Never accept replay on it.
    return 0 if sys.stdin.buffer.read(1) == b"" else 15


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
