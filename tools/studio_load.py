"""Exercise a seeded studio over loopback TLS without cloning all its assets."""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import hashlib, os, socket, statistics, subprocess, sys, tempfile, time

repo = Path(__file__).resolve().parents[1]
binary = repo / "target/release"
hub, fixture = [Path(x).resolve() for x in sys.argv[1:]]
with tempfile.TemporaryDirectory(prefix="studio-") as tmp:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        addr = sock.getsockname()
    host = "%s:%s" % addr
    server = subprocess.Popen([binary/"vcs-server", "serve", hub, host])
    try:
        start = time.monotonic()
        while server.poll() is None and time.monotonic()-start < 120:
            try:
                socket.create_connection(addr, timeout=.1).close()
                break
            except OSError:
                time.sleep(.05)
        else:
            raise RuntimeError("studio failed to start")
        print("server ready %.2fs" % (time.monotonic()-start), flush=True)
        def run(i, *args):
            user = "dev%02d" % (i%12)
            env = dict(os.environ, STACK_CA=str(hub/"cert.pem"), STACK_KEY=str(hub/(user+".secret")), STACK_USER=user)
            path = Path(tmp)/str(i)
            path.mkdir(exist_ok=True)
            return subprocess.check_output([binary/"vcs", *args], cwd=path, env=env, text=True, timeout=180)
        def client(i):
            run(i, "init")
            run(i, "remote", "https://"+host)
            assert "release5" in run(i, "stream", "list")
            start = time.monotonic()
            assert run(i, "locks").strip() == "{}"
            middle = time.monotonic()
            rev = [1,10000,20000,30000,40000,50000][i%6]
            run(i, "fetch-file", "build%d"%rev, "logic/world.gd", "world.gd")
            elapsed = time.monotonic()-middle
            assert (Path(tmp)/str(i)/"world.gd").read_text() == "extends Node\nconst WORLD_REVISION = %d\n"%rev
            return middle-start, elapsed
        with ThreadPoolExecutor(max_workers=20) as pool:
            samples = list(pool.map(client, range(20)))
        for name, series in zip(["locks","fetch-file"],zip(*samples)):
            print("%s n=20 median %.1fms p95 %.1fms"%(name,statistics.median(series)*1000,sorted(series)[18]*1000), flush=True)
        start = time.monotonic()
        run(0,"fetch-file","build1","sources00/terrain/0.tiff","original.tiff")
        def digest(path):
            sha = hashlib.sha256()
            with path.open("rb") as f:
                for buf in iter(lambda: f.read(1<<20),b""):
                    sha.update(buf)
            return sha.digest()
        assert digest(Path(tmp)/"0/original.tiff")==digest(fixture/"masters/terrain-0000.tiff")
        print("historical TIFF verified %.2fs"%(time.monotonic()-start),flush=True)
        start = time.monotonic()
        rows=run(1,"history","logic/world.gd").splitlines()
        assert len(rows)==50000 and "simulation 50000" in rows[0] and "simulation 1" in rows[-1]
        print("50,000 history rows verified %.2fs"%(time.monotonic()-start))
        import ssl, urllib.request
        start = time.monotonic()
        ticket = run(2,"web-login").strip()
        with urllib.request.urlopen(ticket, context=ssl.create_default_context(cafile=str(hub/"cert.pem")), timeout=90) as page:
            assert page.read().count(b"<article>")==100
        print("100 open reviews in %.2fs"%(time.monotonic()-start), flush=True)
        start = time.monotonic()
        preview = run(3,"review","%032x"%50100,"../preview")
        assert "WORLD_REVISION = 50100" in preview
        assert (Path(tmp)/"preview/logic/world.gd").read_text().endswith("50100\n")
        print("stack tip preview %.2fs"%(time.monotonic()-start),flush=True)
        start = time.monotonic()
        run(3,"comment","%032x"%50100,"--line","logic/world.gd","2","Verify final world revision")
        print("anchored comment acknowledged %.2fs"%(time.monotonic()-start),flush=True)
        run(4,"review","%032x"%50100)
        assert "logic/world.gd:2" in (Path(tmp)/"4/.vcs/review.html").read_text()
        print("second user verified anchor",flush=True)
    finally:
        server.terminate()
        server.wait(timeout=30)
