"""Exercise the versioned MCP tools subset with Python's HTTP/1.1 client."""
import http.client
import json
import secrets
import subprocess
import time
from pathlib import Path
from unittest import TestCase


ROOT = Path(__file__).resolve().parents[2]
CHECK = TestCase()
VERSION = "2026-07-28"
REQUEST_ID = 9007199254740993


def build():
    result = subprocess.run(
        ["cargo", "build", "--locked", "-p", "toma-http1", "--example",
         "mcp-loopback", "--message-format=json"],
        cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True,
    )
    for line in result.stdout.splitlines():
        event = json.loads(line)
        if event.get("executable") and event["target"]["name"] == "mcp-loopback":
            return event["executable"]
    raise RuntimeError("missing MCP fixture")


def request(token, method="tools/list", name=None, text="工单-7"):
    headers = {
        "Authorization": "Bearer " + token,
        "Accept": "application/json, text/event-stream",
        "Content-Type": "application/json",
        "Mcp-Protocol-Version": VERSION,
        "Mcp-Method": method,
    }
    params = {"_meta": {"io.modelcontextprotocol/protocolVersion": VERSION}}
    if name is not None:
        headers["Mcp-Name"] = name
        params.update(name=name, arguments={"input": text})
    message = {"jsonrpc": "2.0", "id": REQUEST_ID, "method": method, "params": params}
    body = json.dumps(message, ensure_ascii=False).encode()
    headers["Content-Length"] = str(len(body))
    return headers, body


def response(connection, expected):
    with connection.getresponse() as reply:
        CHECK.assertEqual(reply.status, expected)
        CHECK.assertEqual(reply.getheader("Cache-Control"), "no-store")
        data = reply.read()
        if expected != 200:
            CHECK.assertEqual(data, b"")
            if expected == 401:
                CHECK.assertEqual(reply.getheader("WWW-Authenticate"), "Bearer")
            return None
        CHECK.assertEqual(reply.getheader("Content-Type"), "application/json")
        CHECK.assertNotIn(b"private_lookup", data)
        envelope = json.loads(data)
        CHECK.assertEqual(envelope["jsonrpc"], "2.0")
        CHECK.assertEqual(envelope["id"], REQUEST_ID)
        return envelope


def verify(host, port, reader, guest):
    def connect():
        return http.client.HTTPConnection("127.0.0.1", port, timeout=3)

    def post(payload, expected=200):
        headers, body = payload
        conn = connect()
        try:
            conn.request("POST", "/mcp", body=body, headers=headers)
            return response(conn, expected)
        finally:
            conn.close()

    def probe(expected):
        # An invalid credential cannot trigger a business operation.
        for _ in range(100):
            conn = connect()
            try:
                headers, body = request("invalid")
                conn.request("POST", "/mcp", body=body, headers=headers)
                with conn.getresponse() as reply:
                    CHECK.assertIn(reply.status, (401, 429))
                    CHECK.assertEqual(reply.read(), b"")
                    if reply.status == expected:
                        return
            finally:
                conn.close()
            time.sleep(0.01)
        CHECK.fail("MCP slot did not reach expected state")

    post(request("invalid"), 401)
    post(request(reader, "initialize"), 400)
    headers, body = request(reader)
    post(({**headers, "Origin": "https://example.invalid"}, body), 403)
    post(({**headers, "Mcp-Protocol-Version": "other"}, body), 400)
    duplicate = body[:-1] + b', "id": 9}'
    post(({**headers, "Content-Length": str(len(duplicate))}, duplicate), 400)
    visible = post(request(reader))["result"]["tools"]
    CHECK.assertEqual([item["name"] for item in visible], ["query"])
    CHECK.assertEqual(post(request(guest))["result"]["tools"], [])
    denied = post(request(guest, "tools/call", "query"))["error"]
    CHECK.assertEqual(denied, post(request(guest, "tools/call", "unknown"))["error"])
    CHECK.assertEqual(denied["code"], -32602)
    CHECK.assertNotIn("工单", json.dumps(denied, ensure_ascii=False))

    headers, body = request(reader, "tools/call", "query")
    post(({**headers, "Mcp-Name": "different"}, body), 400)
    # Drop a partial request and prove the slot was released before the
    # endpoint deadline. The next valid operation uses a fresh connection.
    conn = connect()
    try:
        conn.request("POST", "/mcp", body=body[:-1], headers=headers)
        probe(429)
    finally:
        conn.close()
    probe(401)
    result = post((headers, body))["result"]
    CHECK.assertFalse(result["isError"])
    CHECK.assertEqual(result["structuredContent"], {"output": "工单-7"})

    # Revoke after admission but before sending the final byte. The host
    # acknowledges via its private pipe, never via a public admin method.
    conn = connect()
    try:
        conn.request("POST", "/mcp", body=body[:-1], headers=headers)
        probe(429)
        host.stdin.write(b"R")
        host.stdin.flush()
        CHECK.assertEqual(host.stdout.readline().strip(), b"revoked")
        conn.send(body[-1:])
        response(conn, 401)
    finally:
        conn.close()
    post(request(reader), 401)
    CHECK.assertEqual(post(request(guest))["result"]["tools"], [])


def main():
    executable = build()
    reader, guest = secrets.token_hex(32), secrets.token_hex(32)
    # A malformed pipe or two identical capabilities must not produce a port.
    for credentials in (b"short", (reader * 2).encode("ascii")):
        denied = subprocess.run([executable], input=credentials, capture_output=True, timeout=3)
        CHECK.assertNotEqual(denied.returncode, 0)
        CHECK.assertEqual(denied.stdout, b"")
        CHECK.assertFalse(reader.encode("ascii") in denied.stderr, "credential in startup error")
    with subprocess.Popen([executable], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as host:
        try:
            host.stdin.write((reader + guest).encode("ascii"))
            host.stdin.flush()
            port = int(host.stdout.readline())
            CHECK.assertTrue(0 < port <= 65535)
            verify(host, port, reader, guest)
            host.stdin.close()
            CHECK.assertEqual(host.stdout.readline().strip(), b"stopped")
            CHECK.assertEqual(host.wait(timeout=5), 0)
        finally:
            if host.poll() is None:
                host.kill()
    print("mcp-loopback visible=1 guest=0 call=true disconnect=true revoked=true stopped=true")


if __name__ == "__main__":
    main()
