"""Supervise a local Toma child. Run from the workspace root with Python 3."""
from http.client import HTTPConnection
import json
from pathlib import Path
from queue import Queue
import secrets
import subprocess
import sys
from threading import Thread


def binary():
    build = subprocess.run(
        ["cargo", "build", "--locked", "-p", "toma-local-server",
         "--message-format=json"],
        stdout=subprocess.PIPE, text=True, check=True,
    )
    for line in build.stdout.splitlines():
        event = json.loads(line)
        if event.get("executable") and event["target"]["name"] == "toma-local-server":
            return Path(event["executable"])
    raise RuntimeError("local server was not built")


def receive(stream, events):
    for line in stream:
        events.put(line)


def request(port, token, alias, text, status):
    conn = HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        conn.request(
            "POST", "/v1/runs", json.dumps(dict(agent=alias, input=text)),
            {"Authorization": "Bearer " + token, "Content-Type": "application/json"},
        )
        response = conn.getresponse()
        expected = dict(output=text, steps=2) if status == 200 else dict(error=status)
        if response.status != status or json.load(response) != expected:
            raise RuntimeError("unexpected reply")
    finally:
        conn.close()


def supervise(args, grant, calls):
    with subprocess.Popen(
        [binary(), *args],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, encoding="utf-8",
    ) as child:
        try:
            events = Queue()
            Thread(target=receive, args=(child.stdout, events), daemon=True).start()
            child.stdin.write(json.dumps(grant) + "\n")
            child.stdin.flush()
            event = json.loads(events.get(timeout=10))
            if event.get("status") != "ready":
                raise RuntimeError("expected ready")
            for call in calls:
                request(event["port"], *call)
            child.stdin.close()
            if json.loads(events.get(timeout=10)) != dict(status="stopped", accepted=len(calls), failed=0):
                raise RuntimeError("unexpected shutdown")
            if child.wait(timeout=5) != 0:
                raise RuntimeError("server failed")
        finally:
            if child.poll() is None:
                child.kill()


def main():
    operator = secrets.token_hex(32)
    if len(sys.argv) == 1:
        grant = dict(tenant="demo", subject="reader", session="dialog", alias="desk",
                     version="v1", bearer=operator)
        supervise(["examples/hello-agent/agent.toml"], grant, [(operator, "desk", "hello", 200)])
        print("local-server ready=true output=hello steps=2 stopped=true")
    elif sys.argv[1:] == ["--registry"]:
        reader = secrets.token_hex(32)
        grant = dict(grants=[
            dict(tenant="north", subject="ops", session="s", bearer=operator,
                 aliases=["desk", "orders"]),
            dict(tenant="south", subject="ops", session="s", bearer=reader, aliases=["desk"]),
        ])
        supervise(["--registry", "examples/local-server/registry.toml"], grant, [
            (operator, "desk", "ticket-7", 200),
            (operator, "orders", "order-2", 200),
            (reader, "orders", "order-2", 403),
            (reader, "desk", "ticket-9", 200),
        ])
        print("local-registry templates=2 tenants=2 authorized=3 denied=1 stopped=true")
    else:
        raise SystemExit("usage: run.py [--registry]")


if __name__ == "__main__":
    main()
