"""Compare two exact revisions of a painted terrain in disposable repositories."""
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from PIL import Image

target = Path(__file__).resolve().parents[1] / "target"
asset = Path(sys.argv[1]).resolve()
filename = "source.tiff"


def sha(path):
    h = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


def bench(tool, root, painted, hashes):
    work, home = root / "game", root / "home"
    work.mkdir()
    home.mkdir()
    path = work / filename
    name = "git" if tool == "git-lfs" else tool
    exe = target / ("release" if name == "vcs" else "baselines") / name
    env = dict(os.environ, HOME=str(home), PWD=str(work), GIT_CONFIG_NOSYSTEM="1",
               GIT_CONFIG_GLOBAL=os.devnull, GIT_AUTHOR_NAME="Studio", GIT_AUTHOR_EMAIL="dev@example.test",
               GIT_COMMITTER_NAME="Studio", GIT_COMMITTER_EMAIL="dev@example.test",
               P4USER="dev", P4CLIENT="studio", P4CONFIG="unused", P4ENVIRO=str(home/"p4env"),
               P4TICKETS=str(home/"tickets"))

    def run(*args, stdin=None):
        r = subprocess.run([str(exe) if exe.exists() else name, *args], cwd=work, env=env,
                           input=stdin, text=True, capture_output=True, timeout=180)
        if r.returncode:
            raise RuntimeError((args, r.stdout[:300], r.stderr[:300]))
        return r.stdout

    def allocated():
        # Include server, archive, local metadata and cache. Ignore the working TIFF.
        return sum(f.stat().st_blocks * 512 for f in root.rglob("*") if f != path and f.is_file())

    server = None
    try:
        if tool == "p4":
            with socket.socket() as sock:
                sock.bind(("127.0.0.1", 0))
                env["P4PORT"] = "127.0.0.1:%d" % sock.getsockname()[1]
            server = subprocess.Popen([target/"baselines/p4d", "-r", home, "-p", env["P4PORT"],
                                       "-L", home/"log"], cwd=home, env=env, stdout=subprocess.DEVNULL)
            for _ in range(100):
                try:
                    run("info")
                    break
                except RuntimeError:
                    time.sleep(.05)
            password = secrets.token_hex(18) + "Az7!"
            run("passwd", stdin=password+"\n"+password+"\n")
            run("login", stdin=password+"\n")
            run("client", "-i", stdin=f"Client: studio\nRoot: {work}\nView:\n\t//depot/... //studio/...\n")
        elif tool == "lore":
            run("repository", "create", "--offline", "terrain")
        else:
            run("init")
            if tool == "git-lfs":
                run("lfs", "install", "--local")
                run("lfs", "track", "*.tiff")
        ids = []
        sizes = [allocated()]
        record = []
        for i, source in enumerate([asset, painted]):
            if tool == "p4" and i:
                run("edit", filename)
            shutil.copyfile(source, path)
            start = time.monotonic()
            msg = ("Terrain", "Paint shoreline")[i]
            if name == "git":
                run("add", ".")
                run("commit", "-qm", msg)
            elif tool == "lore":
                run("stage", filename)
                ids.append(re.search(r"Signature\s*:\s*([a-f0-9]+)", run("commit", msg))[1])
            elif tool == "p4":
                if not i:
                    run("add", "-t", "binary", filename)
                run("submit", "-d", msg)
            else:
                if not i:
                    run("track", filename)
                run("record", msg, "--", filename)
            record.append(round(time.monotonic()-start, 4))
            sizes.append(allocated())
            if tool == "git-lfs":
                assert hashes[i] in run("cat-file", "-p", "HEAD:"+filename)
        restore = []
        for i in range(2):
            start = time.monotonic()
            if name == "git":
                run("checkout", ("HEAD~1", "HEAD")[i], "--", filename)
            elif tool == "lore":
                run("sync", ids[i])
            elif tool == "p4":
                run("sync", filename+"#"+str(i+1))
            else:
                run(("prev", "next")[i])
            restore.append(round(time.monotonic()-start, 4))
            assert sha(path) == hashes[i], (tool, i)
        print(json.dumps(dict(tool=tool, file_bytes=asset.stat().st_size, sha256=hashes,
                              record_s=record, restore_s=restore, allocated_bytes=sizes,
                              growth_bytes=sizes[2]-sizes[1])), flush=True)
    finally:
        if server:
            server.terminate()
            server.wait(timeout=15)


with tempfile.TemporaryDirectory() as temp:
    painted = Path(temp) / "paint.tiff"
    with Image.open(asset) as image:
        assert image.size == (8192, 8192) and image.mode == "RGBA"
        image.paste((85, 147, 48, 255), (3072, 5120, 3584, 5632))
        image.save(painted, compression="raw")
    hashes = [sha(asset), sha(painted)]
    assert hashes[0] != hashes[1]
    for tool in sys.argv[2:] or ["vcs", "lore", "git-lfs", "p4", "git"]:
        with tempfile.TemporaryDirectory() as folder:
            bench(tool, Path(folder).resolve(), painted, hashes)
