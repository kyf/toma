#!/usr/bin/python3 -ISu
"""Pinned, single-use guest. Only a one-line arithmetic edit is supported."""
import json
import os
from pathlib import Path
import py_compile
import socket
import subprocess
import sys
import time


def isolation():
    assert os.getuid() == 65534
    assert not os.environ.get("TOMA_HOST_ONLY")
    assert not Path("/var/run/docker.sock").exists()
    # Only the container supervisor and this one child are running.
    assert Path("/proc/1/cmdline").read_bytes().split(b"\0")[0] == b"/usr/bin/timeout"
    assert os.getppid() == 1
    status = Path("/proc/self/status").read_text()
    assert "NoNewPrivs:\t1" in status
    assert "CapEff:\t0000000000000000" in status
    assert "Seccomp:\t2" in status
    assert Path("/sys/fs/cgroup/pids.max").read_text().strip() == "16"
    assert Path("/sys/fs/cgroup/memory.max").read_text().strip() == "268435456"
    assert Path("/sys/fs/cgroup/cpu.max").read_text().split() == ["5000", "10000"]
    assert "ro" in next(line.split()[3].split(",") for line in
                        Path("/proc/mounts").read_text().splitlines() if line.split()[1] == "/")
    assert socket.if_nameindex() == [(1, "lo")]
    assert Path.cwd() == Path("/tmp")
    assert subprocess.check_output(
        ["/usr/bin/node", "--no-warnings", "-e", "console.log(6*7)"],
        timeout=4, env={}).strip() == b"42"


def reply(request, **data):
    data["resultType"] = "complete"
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": data}), flush=True)


def check_patch(patch):
    # An allowlisted hunk is parsed as data. Paths, test code and command are fixed.
    prefix = "--- a/calc.py\n+++ b/calc.py\n@@ -2 +2 @@\n-    return a - b\n+    return a "
    if patch not in [prefix + op + " b\n" for op in ["+", "-", "*"]]:
        return {"built": False, "passed": 0}
    base = Path("/opt/toma/calc.py").read_text()
    before, after = patch.splitlines()[-2:]
    assert base.splitlines()[1] == before[1:]
    Path("calc.py").write_text(base.replace(before[1:], after[1:], 1))
    py_compile.compile("calc.py", doraise=True)
    tested = subprocess.run(["/usr/bin/python3", "-IS", "/opt/toma/test_calc.py"],
                            capture_output=True, timeout=3, check=False, env={})
    if tested.returncode != 0:
        return {"built": True, "passed": 0}
    return {"built": True, "passed": int(tested.stdout)}


def main():
    request = json.loads(sys.stdin.buffer.readline(8192))
    if request.get("probe") == "overflow":
        sys.stderr.buffer.write(b"x" * 65536)
        return
    if request.get("probe") == "hold":
        print("ready", flush=True)
        time.sleep(60)
        return
    if request.get("probe") == "limits":
        try:
            isolation()
        except Exception as exc:
            # Report the failing check, never the exception text or host details.
            frame = exc.__traceback__
            while frame and frame.tb_frame.f_code is not isolation.__code__:
                frame = frame.tb_next
            print(f"probe_failed={frame.tb_lineno if frame else 0}", flush=True)
            raise
        print("isolated", flush=True)
        return
    isolation()
    assert request["method"] == "tools/list"
    reply(request, tools=[json.loads(Path("/opt/toma/tool.json").read_text())])
    call = json.loads(sys.stdin.buffer.readline(8192))
    assert call["method"] == "tools/call" and call["params"]["name"] == "check_patch"
    result = check_patch(call["params"]["arguments"]["patch"])
    reply(call, content=[], structuredContent=result)


if __name__ == "__main__":
    main()
