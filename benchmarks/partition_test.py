"""Loopback peer isolation for the unmodified release binaries. Python 3.9+."""
import asyncio
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import socket
import ssl
import sys
import tempfile
import time
import urllib.request

bin_dir = Path(__file__).resolve().parents[1] / "target/release"
server, cli = bin_dir / "vcs-server", bin_dir / "vcs"


class Links:
    """One CONNECT listener per voter. No TLS interception. Only test ports are allowed."""
    def __init__(self, addresses):
        self.addresses = addresses
        self.open = {}
        self.denied = Counter()
        self.sent = Counter()
        self.cut = set()
        self.stall = False
        self.listeners = []

    async def start(self, source):
        listener = await asyncio.start_server(
            lambda r, w: self.relay(source, r, w), "127.0.0.1", 0)
        self.listeners.append(listener)
        return "http://127.0.0.1:%d" % listener.sockets[0].getsockname()[1]

    def partition(self, minority=(), stall=False, direction=None):
        self.cut = {(i, j) for i in self.addresses for j in self.addresses
                    if (i in minority) != (j in minority)}
        if direction:
            self.cut = {(i,j) for i,j in self.cut if (i in minority) == (direction=="out")}
        self.stall = stall
        self.sent.clear()
        self.denied.clear()
        # On healing, discard stale sockets including incomplete TLS records.
        for w, edge in list(self.open.items()):
            if not self.cut or (edge in self.cut and not stall):
                w.close()

    def block_stores(self, stores):
        self.cut = {(i,j) for i,j in self.cut if j>0}
        self.cut.update((i,j) for i in self.addresses if i>0 for j in stores)
        for w, edge in list(self.open.items()):
            if edge[1]<0 and edge in self.cut:
                w.close()

    async def relay(self, source, reader, writer):
        tasks = []
        upstream = None
        try:
            msg = await asyncio.wait_for(reader.readuntil(b"\r\n\r\n"), 3)
            method, dest, _ = msg.split(b"\r\n")[0].decode().split()
            allowed = {addr: i for i, addr in self.addresses.items()}
            if method != "CONNECT" or dest not in allowed:
                return
            edge = source, allowed[dest]
            self.open[writer] = edge
            if edge in self.cut and not self.stall:
                self.denied[edge] += 1
                return
            remote, upstream = await asyncio.open_connection("127.0.0.1", int(dest.split(":")[1]))
            writer.write(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            await writer.drain()

            async def copy(src, dst):
                while True:
                    buf = await src.read(65536)
                    if not buf:
                        break
                    if edge in self.cut:
                        self.denied[edge] += 1
                        if not self.stall:
                            break
                        continue
                    if src is reader:
                        self.sent[edge] += len(buf)
                    dst.write(buf)
                    await dst.drain()

            tasks = [asyncio.create_task(copy(reader, upstream)), asyncio.create_task(copy(remote, writer))]
            await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
        except (OSError, asyncio.IncompleteReadError, asyncio.TimeoutError):
            pass
        finally:
            for task in tasks:
                task.cancel()
            if tasks:
                await asyncio.gather(*tasks, return_exceptions=True)
            self.open.pop(writer, None)
            writer.close()
            if upstream:
                upstream.close()


async def trial(root, width, stall, direction=None):
    ids = list(range(1, width+1))
    sockets = [socket.socket() for _ in ids]
    for s in sockets:
        s.bind(("127.0.0.1", 0))
    addresses = {i: "127.0.0.1:%s" % s.getsockname()[1] for i, s in zip(ids, sockets)}
    urls = {i: "https://" + address for i, address in addresses.items()}
    store_ids = [-1,-2,-3] if direction else []
    pool = root/"storage"
    store_processes = []
    store_addresses = {}
    for i in store_ids:
        s = socket.socket()
        s.bind(("127.0.0.1", 0))
        sockets.append(s)
        store_addresses[i] = f"127.0.0.1:{s.getsockname()[1]}"
    links = Links({**addresses, **store_addresses})
    nodes = {i: root/f"studio/node{i}" for i in ids}
    env = {k: v for k, v in os.environ.items() if not k.lower().endswith("_proxy")}
    env.update(STACK_CA=str(root/"studio/cert.pem"), STACK_USER="admin",
               STACK_KEY=str(root/"seed/admin.secret"))
    processes = {}
    media = hashlib.shake_256(b"test binary").digest(3 << 20)
    script = "extends Node\nconst SPEED = 21\n"

    async def command(*args, client=None, refuse=False):
        path = root / str(client) if client else root
        path.mkdir(exist_ok=True)
        identity = env
        if client == "reviewer":
            identity = dict(env, STACK_USER="reviewer", STACK_KEY=str(root/"seed/reviewer.secret"))
        p = await asyncio.create_subprocess_exec(*args, cwd=path, env=identity,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
        try:
            out, err = await asyncio.wait_for(p.communicate(), 35)
        finally:
            if p.returncode is None:
                p.kill()
                await p.wait()
        message = (out + err).decode().strip()
        assert bool(p.returncode) == bool(refuse), (args, p.returncode, message[:250])
        if refuse == "replicas":
            assert "insufficient storage replicas" in message, message
        elif refuse:
            assert any(s in message.lower() for s in ("quorum", "leader", "unavailable")), message
        return message

    def status(i):
        with opener.open(urls[i]+"/cluster/status", timeout=2) as resp:
            return {k:int(v) for k,v in (part.split("=") for part in resp.read().decode().split())}

    async def converge(group, minimum=1):
        end = time.monotonic()+40
        rows = []
        while time.monotonic()<end:
            assert all(p.returncode is None for p in processes.values())
            try:
                rows = [await asyncio.to_thread(status, i) for i in group]
                if (all(r["leader"] == rows[0]["leader"] in group for r in rows)
                    and all(r["applied"] == rows[0]["applied"] >= minimum for r in rows)):
                    return rows[0]["leader"], rows[0]["applied"]
            except OSError:
                pass
            await asyncio.sleep(.08)
        raise AssertionError(("no convergence", group, rows))

    async def start():
        for i in ids:
            proxy = await links.start(i)
            processes[i] = await asyncio.create_subprocess_exec(server, "serve", nodes[i],
                env=dict(env, HTTPS_PROXY=proxy, https_proxy=proxy, NO_PROXY="", no_proxy=""),
                stdout=asyncio.subprocess.DEVNULL)

    async def stop():
        for p in processes.values():
            if p.returncode is None:
                p.terminate()
        for p in processes.values():
            await asyncio.wait_for(p.wait(), 12)
        processes.clear()
        for listener in links.listeners:
            listener.close()
            await listener.wait_closed()
        links.listeners.clear()
        links.partition()

    async def inspect(stage):
        for i in ids:
            locks = await command(cli, "locks", client=i)
            assert "before-cut" in locks and "majority-only" in locks and "minority-only" not in locks, locks
            assert "shared.psd" in locks
            dest = f"fresh-{stage}-{i}"
            await command(cli, "clone", urls[i], client=dest)
            assert (root/dest/"ship.bin").read_bytes() == media
            assert (root/dest/"player.gd").read_text() == script
            assert "during-cut" in await command(cli, "labels", client=dest)

    try:
        await command(server, "init", root/"seed")
        await command(server, "add-user", root/"seed", "reviewer")
        args = []
        if direction:
            await command(server, "storage-init", pool, *store_addresses.values())
            args = ["--storage", pool/"storage.cbor"]
            env.update(STACK_STORAGE_SCAN_SECONDS="0", STACK_DIRECT_ONLY="1")
        await command(server, "cluster-init", root/"seed", root/"studio", *args, *addresses.values())
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}),
            urllib.request.HTTPSHandler(context=ssl.create_default_context(cafile=env["STACK_CA"])))
        for s in sockets:
            s.close()
        for i in store_ids:
            store_processes.append(await asyncio.create_subprocess_exec(
                server, "storage-serve", pool/f"store{-i}", env=env, stdout=asyncio.subprocess.DEVNULL))
        await start()
        leader, _ = await converge(ids)
        assert links.open, "No peer connections used the fault injector"
        for i in ids:
            await command(cli, "clone", urls[i], client=i)
        await command(cli, "lock", "before-cut.psd", client=leader)
        leader, before = await converge(ids)
        minority = [leader] + [i for i in ids if i != leader][:width//2-1]
        majority = [i for i in ids if i not in minority]
        begin = time.monotonic()
        links.partition(minority, stall, direction)
        if direction:
            links.block_stores([-2,-3])
        early_refusal = asyncio.create_task(command(
            cli, "lock", "minority-only.psd", client=leader, refuse=True))
        successor, _ = await converge(majority)
        elected = time.monotonic()-begin
        await command(cli, "lock", "majority-only.psd", client=successor)
        await command(cli, "lock", "shared.psd", client=successor)
        # A real two-layer review, with both participants pinned to the new leader.
        await command(cli, "clone", urls[successor], client="reviewer")
        workspace = root/str(successor)
        (workspace/"ship.bin").write_bytes(media)
        (workspace/"player.gd").write_text("extends Node\n")
        await command(cli, "record", "Import ship", "--", "ship.bin", "player.gd", client=successor)
        (workspace/"player.gd").write_text(script)
        tip = await command(cli, "record", "Tune movement", "--", "player.gd", client=successor)
        if direction:
            await command(cli, "submit", "--stack", client=successor, refuse="replicas")
            assert "No open stacks" in await command(cli, "inbox", client="reviewer")
            assert all(links.denied[successor,i] for i in (-2,-3))
            # An impossible quorum can cancel the first PUT before it finishes.
            assert all(not list((pool/f"store{n}/packs").glob("*.xorb")) for n in (2,3))
            assert all(p.returncode is None for p in store_processes)
            await command(cli, "lock", "while-storage-limited.psd", client=successor)
            links.block_stores([-3])
        await command(cli, "submit", "--stack", client=successor)
        if direction:
            copies = [{p.name: hashlib.sha256(p.read_bytes()).hexdigest()
                       for p in (pool/f"store{-i}/packs").glob("*.xorb")} for i in store_ids]
            assert copies[0] and copies[0] == copies[1] and not copies[2]
            assert all(links.sent[successor,i] > len(media) for i in (-1,-2))

        patch = await command(cli, "review", "--stack", tip, client="reviewer")
        assert "SPEED = 21" in patch and "ship.bin" in patch
        await command(cli, "approve", "--stack", tip, "--all", client="reviewer")
        await command(cli, "land", client=successor)
        await command(cli, "label", "during-cut", client=successor)
        await early_refusal
        _, advanced = await converge(majority, before+2)
        assert "majority-only" in await command(cli, "locks", client=majority[-1])
        for i in minority:
            await command(cli, "lock", "minority-only.psd", client=i, refuse=True)
            await command(cli, "locks", client=i, refuse=True)
            applied = (await asyncio.to_thread(status, i))["applied"]
            if direction == "out":
                # A follower may apply entries it receives even though its
                # own quorum requests cannot reach the new leader.
                assert before <= applied <= advanced
            else:
                assert applied == before
        assert all(p.returncode is None for p in processes.values())
        for a, b in [(majority,minority),(minority,majority)]:
            edges = [(i,j) for i in a for j in b]
            if edges[0] in links.cut:
                assert sum(links.denied[e] for e in edges)>0
            else:
                assert sum(links.sent[e] for e in edges)>0
        blocked = sum(n for (_,j), n in links.denied.items() if j>0)
        extra = {}
        if direction:
            extra = dict(blocked_from=direction, storage_refusal=True,
                         matching_packs=len(copies[0]), minority_applied=applied)
        begin = time.monotonic()
        links.partition()
        _, final = await converge(ids, advanced)
        healed = time.monotonic()-begin
        await inspect("heal")
        await stop()
        await start()
        await converge(ids, final)
        await inspect("restart")
        await stop()
        for node in nodes.values():
            await command(server, "doctor", node)
        journals = {hashlib.sha256((node/"journal").read_bytes()).hexdigest() for node in nodes.values()}
        assert len(journals)==1
        print(json.dumps(dict(voters=width, fault="stall" if stall else "close", isolated=minority,
            successor=successor, election_s=round(elected,3), healing_s=round(healed,3),
            applied_before=before, applied_majority=advanced, blocked_events=blocked,
            rejected_reads=len(minority), rejected_writes=len(minority)+1,
            verified_binary_bytes=len(media), fresh_clones=2*width, journal_sha256=journals.pop(),
            verified_after_restart=True, **extra)), flush=True)
    finally:
        for s in sockets:
            s.close()
        await stop()
        for process in store_processes:
            if process.returncode is None:
                process.terminate()
            await process.wait()


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O to retain test assertions")
    pooled = "--pooled" in sys.argv
    for width in map(int, [s for s in sys.argv[1:] if s != "--pooled"] or ("3", "5")):
        assert width in (3,5)
        for stall, direction in ([(False,"out"),(False,"in")] if pooled else [(False,None),(True,None)]):
            with tempfile.TemporaryDirectory(prefix="stacksave-link-test-") as d:
                asyncio.run(trial(Path(d), width, stall, direction))
