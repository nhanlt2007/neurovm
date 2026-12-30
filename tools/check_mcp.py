"""Subprocess tests for the real stdio server. Deadlines belong to the host."""
import json
import queue
import subprocess
import threading
from pathlib import Path


def frame(method, request_id=None, params=None):
    value = {"jsonrpc": "2.0", "method": method}
    if request_id is not None:
        value["id"] = request_id
    if params is not None:
        value["params"] = params
    return json.dumps(value, separators=(",", ":")).encode() + b"\n"


def check(binary):
    assert __debug__
    p = subprocess.Popen([str(binary), "mcp"], stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    messages = queue.Queue()

    def consume():
        for line in p.stdout:
            messages.put(line)
        messages.put(None)

    reader = threading.Thread(target=consume, daemon=True)
    reader.start()

    def send(data):
        p.stdin.write(data)
        p.stdin.flush()

    def get():
        raw = messages.get(timeout=10)
        assert raw and raw.endswith(b"\n")
        msg = json.loads(raw)
        assert msg["jsonrpc"] == "2.0"
        return msg

    try:
        send(frame("initialize", 1, {"protocolVersion": "2025-11-25",
             "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}))
        assert get()["result"]["protocolVersion"] == "2025-11-25"
        send(frame("notifications/initialized") + frame("tools/list", 2))
        assert len(get()["result"]["tools"]) == 2
        for bad in (Path(__file__).parents[1]/"tests/corpus/malformed.txt").read_bytes().splitlines():
            send(bad+b"\n")
            assert get()["error"]["code"] == -32700
        send(b"\xff\n" + b" " * 262144 + b"\n")
        assert get()["error"]["code"] == -32700
        assert get()["error"]["code"] == -32600
        # A partial line has no response. Exercise a real client read deadline.
        ping = frame("ping", "split")
        send(ping[:-1])
        try:
            messages.get(timeout=0.05)
        except queue.Empty:
            pass
        else:
            raise AssertionError("processed an incomplete frame")
        send(b"\n")
        assert get()["id"] == "split"
        # A completed response can race the cancellation. The next ping
        # must always succeed. A notification must never get its own reply.
        tool = "neurovm_verify_and_run"
        work = {"name": tool, "arguments": {"source":
                "let i=0;while true{i=i+1;}return i;"}}
        send(frame("tools/call", 3, work) +
             frame("notifications/cancelled", params={"requestId": 3}) +
             frame("ping", 4))
        msg = get()
        if msg["id"] == 3:
            assert msg["result"]["isError"]
            msg = get()
        assert msg["id"] == 4
        send(frame("notifications/cancelled", params={"requestId": 3}) +
             frame("tools/call", 5, {"name": tool, "arguments": {"source": "return 42;"}}))
        reply = get()
        assert reply["id"] == 5
        assert json.loads(reply["result"]["content"][0]["text"])["result"] == 42
        p.stdin.close()
        assert p.wait(timeout=10) == 0
        reader.join(timeout=2)
        assert messages.get(timeout=2) is None
    finally:
        if p.poll() is None:
            p.kill()
            p.wait(timeout=5)
        for stream in (p.stdin, p.stdout, p.stderr):
            stream.close()
    # A disconnected host must be able to reap a child mid-frame.
    with subprocess.Popen([str(binary), "mcp"], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE) as child:
        child.stdin.write(b'{"jsonrpc":"2.0"')
        child.stdin.flush()
        child.kill()
        child.wait(timeout=5)
    print("MCP lifecycle, framing, cancellation, timeout and shutdown passed", binary.name)
