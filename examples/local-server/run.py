"""Supervise a local Toma child. Run from the workspace root with Python 3."""
from http.client import HTTPConnection
import json
from pathlib import Path
from queue import Queue
import secrets
import subprocess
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


def main():
    grant = dict(tenant="demo", subject="reader", session="dialog", alias="desk",
                 version="v1", bearer=secrets.token_hex(32))
    with subprocess.Popen(
        [binary(), "examples/hello-agent/agent.toml"],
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
            conn = HTTPConnection("127.0.0.1", event["port"], timeout=5)
            try:
                conn.request(
                    "POST", "/v1/runs", json.dumps(dict(agent="desk", input="hello")),
                    {"Authorization": "Bearer " + grant["bearer"],
                     "Content-Type": "application/json"},
                )
                response = conn.getresponse()
                if response.status != 200 or json.load(response) != dict(output="hello", steps=2):
                    raise RuntimeError("unexpected reply")
            finally:
                conn.close()
            child.stdin.close()
            if json.loads(events.get(timeout=10)) != dict(status="stopped", accepted=1, failed=0):
                raise RuntimeError("unexpected shutdown")
            if child.wait(timeout=5) != 0:
                raise RuntimeError("server failed")
            print("local-server ready=true output=hello steps=2 stopped=true")
        finally:
            if child.poll() is None:
                child.kill()


if __name__ == "__main__":
    main()
