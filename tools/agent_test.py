"""Exercise scoped actors over signed TLS, including a voter loss during review."""

import concurrent.futures
import json
import os
import socket
import ssl
import subprocess
import tempfile
import time
import urllib.request
from pathlib import Path

BIN = Path(__file__).resolve().parents[1] / "target/release"
V, H = BIN / "vcs", BIN / "vcs-server"


def port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def scenario(cluster):
    with tempfile.TemporaryDirectory(prefix="stack-agents-") as tmp:
        root = Path(tmp)
        seed, studio, main = root / "seed", root / "studio", root / "main"
        main.mkdir()
        subprocess.run([H, "init", seed], check=True)
        subprocess.run([H, "add-user", seed, "lead"], check=True)
        ports = [port() for _ in range(3 if cluster else 1)]
        endpoints = [f"127.0.0.1:{p}" for p in ports]
        if cluster:
            subprocess.run([H, "cluster-init", seed, studio, *endpoints], check=True)
        url = ",".join("https://" + e for e in endpoints)
        cert = (studio if cluster else seed) / "cert.pem"

        def env(user):
            return dict(
                os.environ,
                STACK_USER=user,
                STACK_KEY=str(seed / (user + ".secret")),
                STACK_CA=str(cert),
            )

        def run(user, path, *args, fail=None):
            p = subprocess.run(
                [V, "--json", *args],
                check=False,
                cwd=path,
                env=env(user),
                text=True,
                capture_output=True,
                timeout=40,
            )
            assert p.stdout, (args, p.stderr)
            result = json.loads(p.stdout)
            assert result["schema"] == 1 and result["ok"] == (fail is None) == (
                p.returncode == 0
            ), (user, args, result)
            if fail:
                assert result["error"]["code"] == fail, (args, result)
                return result["error"]
            return result["data"]

        procs = []

        def start(i):
            return subprocess.Popen(
                [H, "serve", studio / f"node{i + 1}"]
                if cluster
                else [H, "serve", seed, endpoints[i]]
            )

        try:
            for i in range(len(ports)):
                procs.append(start(i))
            for _ in range(200):
                try:
                    with socket.create_connection(("127.0.0.1", ports[0]), 0.1):
                        break
                except OSError:
                    time.sleep(0.025)

            def admin(*a, **kw):
                return run("admin", main, *a, **kw)

            admin("init")
            admin("remote", url)
            for name, role in (
                ("red", "coder"),
                ("blue", "coder"),
                ("peer", "reviewer"),
                ("other", "reviewer"),
            ):
                pub = subprocess.check_output(
                    [V, "keygen", seed / (name + ".secret")], cwd=root, text=True
                ).strip()
                admin("admin", "enroll-agent", name, pub, role, "3600")
            admin("admin", "enroll", "duplicate", pub, fail="COMMAND_FAILED")
            (main / ".stackpolicy").write_text("auto gd\n")
            (main / "common.gd").write_text("base\n")
            seed_tip = admin("record", "seed", "--", ".stackpolicy", "common.gd")[
                "change"
            ]
            admin("submit", "--stack")
            run("lead", main, "review", "--stack", seed_tip)
            run("lead", main, "approve", "--stack", seed_tip, "--all")
            admin("land")
            admin("workspace", "agent", root / "sparse", "--", "common.gd")
            assert (root / "sparse" / "common.gd").read_text() == "base\n"
            assert not (root / "sparse" / ".stackpolicy").exists()
            (main / "private.txt").write_text("human")
            for name in ("red", "blue", "peer", "other"):
                admin("workspace", "agent", root / name)

            def do(name, *args, **kw):
                return run(name, root / name, *args, **kw)

            def task(name):
                args = (
                    "task",
                    "start",
                    name,
                    "1800",
                    name + " work",
                    "--",
                    "common.gd",
                    name + ".gd",
                )
                row = do(name, *args)
                assert row == do(name, *args)
                return row

            with concurrent.futures.ThreadPoolExecutor(2) as pool:
                red, blue = pool.map(task, ["red", "blue"])
            assert admin("conflicts", "--potential") == {"common.gd": ["blue", "red"]}
            do("blue", "task", "close", "red", red["version"], fail="FORBIDDEN")
            do(
                "peer",
                "task",
                "start",
                "bad",
                "60",
                "forbidden",
                "--",
                "bad",
                fail="FORBIDDEN",
            )
            update = ("task", "update", "blue", blue["version"], "900", "--", "blue.gd")
            blue = do("blue", *update)
            assert do("blue", *update) == blue
            do("blue", *update, "more.gd", fail="TASK_CHANGED")
            assert admin("conflicts", "--potential") == {}

            def record(name, path, text, key):
                f = root / name / path
                f.write_text("old")
                digest = do(name, "record-preview", "--", path)["digest"]
                f.write_text(text)
                args = [
                    "record",
                    "--once",
                    key,
                    "--expect",
                    digest,
                    "save " + path,
                    "--",
                    path,
                ]
                do(name, *args, fail="STALE_REVISION")
                args[4] = do(name, "record-preview", "--", path)["digest"]
                cid = do(name, *args)
                assert do(name, *args) == cid
                args[5] = "other"
                do(name, *args, fail="KEY_REUSED")
                return cid["change"]

            def publish(name, t):
                version = do(name, "show", "--stack", "--version")["version"]
                do(name, "submit", "--stack", "--expect", version)
                return do(name, "task", "request", name, t["version"], "peer")

            rtip = record("red", "red.gd", "red\n", "r1")
            btip = record("blue", "blue.gd", "blue\n", "b1")
            assert do("red", "layers")[-1]["author"] == "red"
            assert rtip != btip
            assert do("red", "status") == []
            red = publish("red", red)
            do("blue", "submit", "--stack")
            blue = do("blue", "task", "attach", "blue", blue["version"])
            assert blue["reviewer"] == ""
            blue = publish("blue", blue)
            assert (
                red["integration"]["state"] == "no_peers"
                and blue["integration"]["clean"]
            )
            assert red["tip"] == rtip and blue["tip"] == btip
            assert (
                do("red", "context", "red.gd", "--online", "--budget", "512")[
                    "entries"
                ][0]["task"]
                == "red"
            )
            review = do("peer", "review", "--stack", rtip)
            if cluster:
                ctx = ssl.create_default_context(cafile=str(cert))

                def status(i):
                    with urllib.request.urlopen(
                        "https://" + endpoints[i] + "/cluster/status",
                        context=ctx,
                        timeout=2,
                    ) as resp:
                        return {
                            k: int(v)
                            for k, v in (
                                x.split("=") for x in resp.read().decode().split()
                            )
                        }

                leader = status(0)["leader"] - 1
                assert 0 <= leader < 3
                start_time = time.monotonic()
                procs[leader].kill()
                procs[leader].wait()
                alive = [i for i in range(3) if i != leader]
                while True:
                    rows = [status(i) for i in alive]
                    elapsed = time.monotonic() - start_time
                    assert elapsed < 30, rows
                    if (
                        rows[0]["leader"] - 1 in alive
                        and rows[0]["leader"] == rows[1]["leader"]
                        and rows[0]["applied"] == rows[1]["applied"]
                    ):
                        print(f"election converged after {elapsed:.2f}s", flush=True)
                        break
                    time.sleep(0.1)
            else:
                procs[0].terminate()
                procs[0].wait()
                procs[0] = start(0)
                time.sleep(0.2)
            assert len(do("peer", "task", "list")["tasks"]) == 2
            verdict = (
                "task",
                "verdict",
                "red",
                red["version"],
                review["digest"],
                "pass",
                "looks good",
            )
            do("other", *verdict, fail="FORBIDDEN")
            do("peer", *verdict[:4], "bad", "pass", "looks good", fail="STALE_REVISION")
            red = do("peer", *verdict)
            assert red["verdict"] == "pass" and do("peer", *verdict) == red
            do("peer", "approve", "--stack", rtip, "--all", fail="FORBIDDEN")
            do("red", "land", fail="FORBIDDEN")
            run("admin", root / "red", "land", fail="APPROVAL_REQUIRED")
            do("red", "admin", "offboard", "peer", fail="FORBIDDEN")
            do("red", "lock", "example.psd", fail="FORBIDDEN")
            assert do("peer", "task", "get", "red") == red
            do("peer", "submit", "--stack", fail="FORBIDDEN")
            assert not admin("review", "--stack", rtip)["layers"][0]["approved"]
            assert admin("integration", "check", "red", "blue")["clean"]
            dest = root / "combined"
            admin("integration", "build", dest, "red", "blue")
            assert (dest / "red.gd").read_text() == "red\n" and (
                dest / "blue.gd"
            ).read_text() == "blue\n"
            assert not (dest / "private.txt").exists()
            (root / "blue" / "blue.gd").write_text("amended\n")
            do("blue", "snapshot")
            do("blue", "submit", "--stack")
            assert next(t for t in admin("task", "list")["tasks"] if t["id"] == "blue")[
                "stale"
            ]
            admin("integration", "check", "red", "blue", fail="STALE_REVISION")
            record("blue", "red.gd", "collision\n", "b2")
            blue = publish("blue", blue)
            assert blue["integration"]["conflicts"] == ["red.gd"]
            err = admin(
                "integration",
                "build",
                root / "blocked",
                "red",
                "blue",
                fail="INTEGRATION_CONFLICT",
            )
            assert (
                err["details"]["conflicts"] == ["red.gd"]
                and not (root / "blocked").exists()
            )
            assert (main / "private.txt").read_text() == "human"
            admin("approve", "--stack", rtip, "--all")
            run("admin", root / "red", "land")
            assert (root / "red" / "red.gd").read_text() == "red\n"
            assert admin("task", "list")["tasks"][0]["stale"]
            do("blue", "task", "close", "blue", blue["version"])
            assert admin("task", "get", "blue")["closed"]
            assert len(admin("task", "list")["tasks"]) == 1
            admin("admin", "offboard", "peer")
            do("peer", "task", "list", fail="AUTH_REQUIRED")
            if not cluster:
                pub = subprocess.check_output(
                    [V, "keygen", seed / "brief.secret"], cwd=root, text=True
                ).strip()
                admin("admin", "enroll-agent", "brief", pub, "coder", "1")
                time.sleep(1.1)
                run("brief", main, "task", "list", fail="AUTH_REQUIRED")
            print(
                "passed", "quorum with leader loss" if cluster else "standalone restart"
            )
        finally:
            for p in procs:
                if p.poll() is None:
                    p.kill()
                p.wait()


if __name__ == "__main__":
    scenario(False)
    scenario(True)
