"""Real grpcio stubs generated from the repository schema, on loopback only."""
import importlib
import json
import secrets
import subprocess
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path
from unittest import TestCase

import grpc
from grpc_tools import protoc


ROOT = Path(__file__).resolve().parents[2]
PROTO = ROOT / "integrations/communication/grpc/proto"
CHECK = TestCase()


def fixture():
    build = subprocess.run(
        ["cargo", "build", "--locked", "-p", "toma-grpc", "--example",
         "grpc-interop", "--message-format=json"],
        cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True,
    )
    for line in build.stdout.splitlines():
        event = json.loads(line)
        if event.get("executable") and event["target"]["name"] == "grpc-interop":
            return event["executable"]
    raise RuntimeError("missing Rust fixture")


@contextmanager
def generated():
    with tempfile.TemporaryDirectory(prefix="toma-grpc-") as directory:
        code = protoc.main([
            "grpc_tools.protoc", f"-I{PROTO}", f"--python_out={directory}",
            f"--grpc_python_out={directory}", str(PROTO / "toma/v1/agent.proto"),
        ])
        CHECK.assertEqual(code, 0)
        sys.path.insert(0, directory)
        try:
            yield (importlib.import_module("toma.v1.agent_pb2"),
                   importlib.import_module("toma.v1.agent_pb2_grpc"))
        finally:
            sys.path.remove(directory)


def verify(channel, signals, auth, pb, services):
    agent = services.AgentStub(channel)
    mailbox = services.MailboxStub(channel)
    text = "查询工单 " + "行" * 64
    run = pb.RunRequest(agent="desk", input=text)
    ticket = pb.MailboxRequest(mailbox="tickets", body=text)
    invalid = (("authorization", "Bearer invalid"),)

    def rejected(expected, method, message, metadata):
        with CHECK.assertRaises(grpc.RpcError) as caught:
            method(message, metadata=metadata, timeout=3)
        CHECK.assertEqual(caught.exception.code(), expected)
        CHECK.assertNotIn(text, caught.exception.details() or "")

    rejected(grpc.StatusCode.UNAUTHENTICATED, agent.Run, run, invalid)
    rejected(grpc.StatusCode.PERMISSION_DENIED, mailbox.Request,
             pb.MailboxRequest(mailbox="support", body=text), auth)
    rejected(grpc.StatusCode.INVALID_ARGUMENT, mailbox.Request,
             pb.MailboxRequest(mailbox="tickets"), auth)
    result = agent.Run(run, timeout=3, metadata=auth)
    CHECK.assertEqual((json.loads(result.output_json), result.steps), (text, 2))
    reply = mailbox.Request(ticket, timeout=3, metadata=auth)
    CHECK.assertEqual((reply.request_id, reply.reply_id, reply.body),
                      (1, 2, "received " + text))

    # Synchronize on real receipt. A failed access probe cannot run an Agent.
    held = mailbox.Request.future(
        pb.MailboxRequest(mailbox="tickets", body="hold-for-reset"),
        timeout=8, metadata=auth,
    )
    CHECK.assertEqual(signals.readline().strip(), "mailbox-received")
    rejected(grpc.StatusCode.RESOURCE_EXHAUSTED, agent.Run, run, invalid)
    CHECK.assertTrue(held.cancel())
    with CHECK.assertRaises(grpc.FutureCancelledError):
        held.result(timeout=2)
    CHECK.assertEqual(signals.readline().strip(), "mailbox-cancelled")
    rejected(grpc.StatusCode.UNAUTHENTICATED, agent.Run, run, invalid)

    # Either peer may notice expiry first. Observe both client status and
    # receiver completion before testing the next request on this channel.
    pending = mailbox.Request.future(
        pb.MailboxRequest(mailbox="tickets", body="hold-for-deadline"),
        timeout=1, metadata=auth,
    )
    CHECK.assertEqual(signals.readline().strip(), "mailbox-waiting")
    with CHECK.assertRaises(grpc.RpcError) as caught:
        pending.result(timeout=4)
    CHECK.assertEqual(caught.exception.code(), grpc.StatusCode.DEADLINE_EXCEEDED)
    CHECK.assertEqual(signals.readline().strip(), "mailbox-finished")
    rejected(grpc.StatusCode.UNAUTHENTICATED, agent.Run, run, invalid)
    final = mailbox.Request(pb.MailboxRequest(mailbox="tickets", body="again"),
                            metadata=auth, timeout=3)
    CHECK.assertGreater(final.request_id, reply.reply_id)
    CHECK.assertGreater(final.reply_id, final.request_id)
    CHECK.assertEqual(final.body, "received again")


def main():
    with generated() as (pb, services), subprocess.Popen(
        [fixture()], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    ) as host:
        try:
            token = secrets.token_hex(32)
            host.stdin.write(token)
            host.stdin.close()
            port = int(host.stdout.readline())
            CHECK.assertTrue(0 < port <= 65535)
            options = (("grpc.enable_http_proxy", 0), ("grpc.enable_retries", 0))
            with grpc.insecure_channel(f"127.0.0.1:{port}", options=options) as channel:
                grpc.channel_ready_future(channel).result(timeout=3)
                auth = (("authorization", "Bearer " + token),)
                verify(channel, host.stdout, auth, pb, services)
            CHECK.assertEqual(host.wait(timeout=5), 0)
        finally:
            if host.poll() is None:
                host.kill()
    print(f"grpc-python sdk={grpc.__version__} generated=true run=true mailbox=true "
          "denied=true reset=true deadline=true recovered=true")


if __name__ == "__main__":
    main()
