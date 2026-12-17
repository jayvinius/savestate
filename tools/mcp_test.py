"""Black-box stdio tool discovery, schema boundaries and repeatable recording."""

import json
import os
import subprocess
import tempfile
from pathlib import Path

V = Path(__file__).resolve().parents[1] / "target/release/vcs"


def rpc(path, write, calls):
    def request(i, method, **params):
        item = {"jsonrpc": "2.0", "method": method, "params": params}
        if i is not None:
            item["id"] = i
        return json.dumps(item) + "\n"

    data = request(
        0,
        "initialize",
        protocolVersion="2025-06-18",
        capabilities={},
        clientInfo={"name": "test", "version": "1"},
    )
    data += request(None, "notifications/initialized")
    data += request(1, "tools/list")
    for i, (name, args) in enumerate(calls, 2):
        data += request(i, "tools/call", name=name, arguments=args)
    p = subprocess.run(
        [V, "mcp", *(["--write"] if write else [])],
        cwd=path,
        env={k: v for k, v in os.environ.items() if not k.startswith("STACK_")},
        text=True,
        input=data,
        capture_output=True,
        timeout=15,
        check=True,
    )
    replies = [json.loads(line) for line in p.stdout.splitlines()]
    assert [r["id"] for r in replies] == list(range(len(calls) + 2))
    names = {t["name"] for t in replies[1]["result"]["tools"]}
    assert ("record" in names) == write
    assert names.isdisjoint({"approve", "land", "admin", "shell"})
    results = []
    for reply in replies[2:]:
        if "error" in reply:
            results.append(reply["error"]["code"])
        else:
            result = json.loads(reply["result"]["content"][0]["text"])
            results.append(result["data"] if result["ok"] else result["error"]["code"])
    return results


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    subprocess.run([V, "init"], cwd=root, check=True)
    assert (
        subprocess.run(
            [V, "mcp", "--write"],
            cwd=root,
            env=dict(os.environ, STACK_USER="admin", STACK_KEY="unused"),
            input=b"",
            capture_output=True,
            check=False,
        ).returncode
        != 0
    )
    files = ["a file.gd", "parent.tscn"]
    (root / files[0]).write_text("extends Node\n")
    (root / files[1]).write_text('[ext_resource path="res://a file.gd"]\n')
    status, preview, invalid, disabled, injected = rpc(
        root,
        False,
        [
            ("status", {}),
            ("preview", {"files": files}),
            ("status", {"cwd": "/"}),
            ("record", {}),
            ("preview", {"files": ["../sibling"]}),
        ],
    )
    assert [r["path"] for r in status] == files
    assert invalid == disabled == -32602 and injected == "COMMAND_FAILED"
    params = {
        "files": files,
        "key": "unique-1",
        "digest": preview["digest"],
        "message": "record 'quotes' and $(text) literally",
    }
    one, two, layers, impact, context, forbidden = rpc(
        root,
        True,
        [
            ("record", params),
            ("record", params),
            ("layers", {}),
            ("impact", {"path": files[0], "budget": 512}),
            ("context", {"path": files[1], "budget": 512}),
            ("approve", {}),
        ],
    )
    assert (
        one == two and len(layers) == 2 and layers[-1]["message"] == params["message"]
    )
    assert impact["entries"] == [{"referenced_by": files[1]}]
    assert {"dependency": files[0]} in context["entries"] and forbidden == -32602
    for n in range(12):
        (root / files[0]).write_text(f"const X = {n}\n")
        subprocess.run(
            [V, "record", "edit", "--", files[0]],
            cwd=root,
            check=True,
            stdout=subprocess.DEVNULL,
        )
    raw = subprocess.check_output([V, "context", files[0], "--budget", "256"], cwd=root)
    assert len(raw) <= 256 and json.loads(raw)["truncated"]
    print("MCP read/write boundaries, JSON, selection, retry and Godot context passed")
