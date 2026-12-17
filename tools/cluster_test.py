"""Exercise independent TLS voters, leader loss, minority isolation and catch-up."""
from pathlib import Path
import json, re, struct, shutil, sqlite3, hashlib, os, socket, ssl, subprocess, tempfile, time, urllib.request

binary=Path(__file__).resolve().parents[1]/"target/release"
hub=Path(os.environ.get("STACK_SERVER_BIN",binary/"vcs-server")).resolve()
cli=binary/"vcs"

def digest(path):
    sha=hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda:f.read(1<<20),b""):
            sha.update(block)
    return sha.digest()

terrain=os.environ.get("STACK_TERRAIN")
replace=os.environ.get("STACK_REPLACE")
external=os.environ.get("STACK_STORAGE")
width=int(os.getenv("STACK_VOTERS","3"))
assert width>=3 and width%2==1
majority=width//2+1

def port():
    with socket.socket() as s:
        s.bind(("127.0.0.1",0))
        return s.getsockname()[1]

with tempfile.TemporaryDirectory(prefix="stacksave-cluster-") as directory:
    root=Path(directory)
    seed=root/"seed"
    cluster=root/"studio"
    nodes={i:cluster/f"node{i}" for i in range(1,width+1)}
    endpoints={i:f"127.0.0.1:{port()}" for i in nodes}
    url=",".join("https://"+v for v in endpoints.values())
    running={}
    subprocess.run([hub,"init",seed],check=True)
    subprocess.run([hub,"add-user",seed,"artist"],check=True)
    stores={}
    pooldir=root/"storage"
    poolargs=[]
    if external:
        addresses={i:f"127.0.0.1:{port()}" for i in range(1,5)}
        init=[hub,"storage-init",pooldir]
        assert subprocess.run([*init,*list(addresses.values())[:2]],capture_output=True).returncode
        assert not pooldir.exists()
        subprocess.run([*init,*list(addresses.values())[:3]],check=True)
        poolargs=["--storage",pooldir/"storage.cbor"]
    def disk(i):return pooldir/f"store{i}"
    def up(i):
        stores[i]=subprocess.Popen([hub,"storage-serve",disk(i)])
        for _ in range(200):
            assert stores[i].poll() is None
            try:
                with socket.create_connection(("127.0.0.1",int(addresses[i].split(":")[1])),timeout=.1):return
            except OSError:time.sleep(.025)
        raise RuntimeError("storage server failed to start")
    def down(i):
        proc=stores.pop(i)
        proc.kill()
        proc.wait(timeout=10)
    subprocess.run([hub,"cluster-init",seed,cluster,*poolargs,*endpoints.values()],check=True)
    ctx=ssl.create_default_context(cafile=str(cluster/"cert.pem"))
    scan_seconds=0
    def start(i):
        running[i]=subprocess.Popen([hub,"serve",nodes[i]],env=dict(os.environ,STACK_STORAGE_SCAN_SECONDS=str(scan_seconds)))
    def stop(i):
        p=running.pop(i)
        p.kill()
        p.wait(timeout=10)
    def status(i):
        with urllib.request.urlopen("https://"+endpoints[i]+"/cluster/status",context=ctx,timeout=1) as r:
            return {k:int(v) for k,v in (f.split("=") for f in r.read().decode().split())}
    def converge():
        before=time.monotonic()
        while time.monotonic()-before<(120 if terrain else 30):
            for p in running.values():
                assert p.poll() is None,"server stopped"
            try:
                rows=[status(i) for i in running]
                leaders={r["leader"] for r in rows}
                if len(leaders)==1 and rows[0]["leader"] in {r["node"] for r in rows} and len({tuple(r[f"voter{k}"] for k in nodes) for r in rows})==1 and len({r["applied"] for r in rows})==1 and rows[0]["applied"]:
                    print("converged",rows,"%.2fs"%(time.monotonic()-before),flush=True)
                    return (rows[0]["leader"]-1)%width+1
            except OSError:
                pass
            time.sleep(.1)
        raise RuntimeError("cluster did not converge")
    def run(*args,user="admin",dest=None,fail=False,reason=None,client=cli):
        path=root/(dest or user)
        path.mkdir(exist_ok=True)
        env=dict(os.environ,STACK_CA=str(cluster/"cert.pem"),STACK_KEY=str(seed/(user+".secret")),STACK_USER=user)
        if external:env["STACK_DIRECT_ONLY"]="1"
        p=subprocess.run([client,*args],cwd=path,env=env,capture_output=True,text=True,timeout=300 if terrain else 40)
        assert bool(p.returncode)==fail,(args,p.stdout,p.stderr)
        if reason:assert reason in p.stderr,(args,p.stderr)
        print(user,args[0],(p.stdout if not fail else p.stderr)[:80],flush=True)
        return p.stdout.strip()
    def review(*args,**kw):
        return run(*args,user="artist",**kw)
    try:
        if external:up(1)
        for i in nodes:start(i)
        first=converge()
        run("clone",url)
        report=json.loads(run("admin","status","--json"))
        assert report["quorum_read"] and all(r["quorum"]==majority and r[f"voter{width}"]==width for r in report["endpoints"].values())
        review("clone",url)
        key=seed/"coder.secret"
        public=subprocess.check_output([cli,"keygen",key],text=True).strip()
        review("admin","enroll","coder",public,fail=True)
        run("admin","enroll","coder",public)
        run("clone",url,user="coder")
        run("lock","art.psd",user="coder")
        run("lock","ship.psd")
        header=struct.pack(">4sH6xHIIHHIIIH",b"8BPS",1,3,1024,1024,8,3,0,0,0,0)
        data=header+hashlib.shake_256(b"cluster terrain").digest(3<<20)
        if terrain:
            terrain=Path(terrain).resolve()
            terrain_hash=digest(terrain)
            shutil.copyfile(terrain,root/"admin/terrain.tiff")
            run("track","terrain.tiff")
        (root/"admin/ship.psd").write_bytes(data)
        if external:
            small=hashlib.shake_256(b"audio").digest(24271)
            (root/"admin/hello.ogg").write_bytes(small)
        src=root/"admin/player.gd"
        src.write_text("extends Node\n")
        base=run("describe","Add ship")
        top=run("new","Tune movement")
        src.write_text("extends Node\nconst SPEED = 20\n")
        lagging=next(i for i in nodes if i!=first)
        stop(lagging)
        run("submit","--stack","--expect","obsolete",fail=True)
        if external:
            # Hold one TLS handshake open while a teammate takes a lock.
            import concurrent.futures
            bind=("127.0.0.1",int(addresses[2].split(":")[1]))
            with socket.socket() as stall, concurrent.futures.ThreadPoolExecutor() as pool:
                stall.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1)
                stall.bind(bind)
                stall.listen()
                stall.settimeout(60)
                job=pool.submit(run,"submit",fail=True)
                conn,_=stall.accept()
                with conn:
                    review("lock","parallel.psd")
                    assert not job.done(),"metadata write waited for storage failure"
                job.result()
            review("unlock","parallel.psd")
            print("Concurrent metadata lock verified during stalled storage upload",flush=True)
            assert "No open stacks" in review("inbox")
            up(2)
        run("submit")
        if external:
            copies=[{x.name:digest(x) for x in (disk(i)/"packs").glob("*.xorb")} for i in (1,2)]
            assert copies[0] and copies[0]==copies[1]
            down(1)
            up(3)
            print("Refused single copy and accepted matching durable replicas",len(copies[0]),flush=True)
        # The majority has already released the inline log copy. The missing
        # voter must catch up by reconstructing the log from immutable packs.
        start(lagging)
        converge()
        if os.getenv("STACK_MEASURE"):
            env=dict(os.environ,STACK_CA=str(cluster/"cert.pem"),STACK_KEY=str(seed/"artist.secret"),STACK_USER="artist")
            samples=[[first],list(nodes)]
            if width==5:
                env["STACK_READERS"]="15"
                samples.insert(1,[first]+[i for i in nodes if i!=first][:2])
            for sample in samples+samples[::-1]:
                subprocess.run([binary/"examples/review_load",top,*["https://"+endpoints[i] for i in sample]],env=env,check=True,timeout=90)
        inbox=review("inbox")
        assert top in inbox and base not in inbox and "0/2 approved" in inbox
        whole=review("review","--stack",top)
        assert "Combined changes" in (root/"artist/.vcs/stack-review.html").read_text()
        assert whole.index(base)<whole.index(top) and "SPEED = 20" in whole
        review("approve","--stack",top,fail=True)
        review("approve","--stack",top,"--all","--expect","obsolete",fail=True)
        review("approve","--stack",top,"--layers","1,3",fail=True)
        run("review","--stack",top)
        run("approve","--stack",top,"--all",fail=True)
        if os.getenv("GODOT"):
            from godot_review_test import approve_first
            review("clone",url,dest="editor")
            def revise():
                src.write_text("extends Node\nconst SPEED = 21\n")
                run("snapshot")
                run("submit","--stack")
            approve_first(root/"editor",cluster/"cert.pem",seed/"artist.secret",revise)
        else:
            assert "Approved 1" in review("approve","--stack",top,"--layers","1")
        run("land",fail=True)
        assert review("review","--stack",top).count("Needs review")==1
        review("comment",top,"--line","player.gd","2","Keep this speed")
        # Keep the additional failed voters unavailable through the whole
        # recovery, including both membership changes. They replay them later.
        missing=[i for i in nodes if i!=first][:width-majority-1]
        for i in missing:stop(i)
        expected=[]
        rounds=int(os.getenv("STACK_WRITES","0"))
        if rounds:
            for prefix in ["steady","election"]:
                expected.extend(f"{prefix}-{i}-{j}" for i in range(12) for j in range(rounds))
                with subprocess.Popen([binary/"examples/write_load",url,top,seed,prefix,str(rounds)],
                        stdout=subprocess.PIPE,text=True,env=dict(os.environ,STACK_CA=str(cluster/"cert.pem"))) as writers:
                    try:
                        assert writers.stdout.readline().strip()=="writing"
                        if prefix=="election":
                            assert writers.poll() is None
                            stop(first)
                        output,_=writers.communicate(timeout=120)
                        assert writers.returncode==0
                        print(prefix,output.strip(),flush=True)
                    finally:
                        if writers.poll() is None:writers.kill()
        else:
            stop(first)
        before=time.monotonic()
        review("approve","--stack",top,"--layers","2")
        print("acknowledged through leader failure %.2fs"%(time.monotonic()-before),flush=True)
        leader=converge()
        assert len(running)==majority
        print("Serving with",width-majority,"of",width,"voters unavailable",flush=True)
        assert "ship.psd" in review("locks")
        run("admin","offboard","coder")
        run("locks",user="coder",fail=True)
        run("admin","enroll","coder",public,fail=True)
        assert "art.psd" not in review("locks")
        run("land","--expect","obsolete",fail=True)
        run("land")
        assert "No open stacks" in review("inbox")
        if external:
            run("clone",url,"--sparse","hello.ogg",dest="direct-sparse")
            assert (root/"direct-sparse/hello.ogg").read_bytes()==small
            assert not (root/"direct-sparse/ship.psd").exists()
            print("Direct sparse storage checkout verified",flush=True)
        if external and terrain and os.getenv("STACK_READ_BASELINE"):
            baseline=Path(os.environ["STACK_READ_BASELINE"]).resolve()
            assert baseline.is_file() and baseline!=cli
            for available in (2,1):
                if available==2:up(1)
                else:down(1)
                for trial in range(4):
                    clients=[("previous",baseline),("parallel",cli)]
                    if trial%2:clients.reverse()
                    for label,exe in clients:
                        dest=f"measure-{available}-{trial}-{label}"
                        clone_started=time.monotonic()
                        run("clone",url,dest=dest,client=exe)
                        seconds=time.monotonic()-clone_started
                        assert digest(root/dest/"terrain.tiff")==terrain_hash
                        assert (root/dest/"ship.psd").read_bytes()==data
                        assert (root/dest/"hello.ogg").read_bytes()==small
                        assert (root/dest/"player.gd").read_bytes()==src.read_bytes()
                        print("READ_SAMPLE",json.dumps(dict(client=label,trial=trial,reachable_copies=available,
                            seconds=round(seconds,5),terrain_sha256=terrain_hash.hex())),flush=True)
                        shutil.rmtree(root/dest)
        review("pull")
        assert (root/"artist/ship.psd").read_bytes()==data
        if terrain: assert digest(root/"artist/terrain.tiff")==terrain_hash
        assert (root/"artist/player.gd").read_bytes()==src.read_bytes()
        run("unlock","ship.psd")
        run("label","post-failover")
        pin=run("pin").split()[0]
        run("evict",pin,fail=True)
        review("admin","backup",fail=True)
        backup=Path(run("admin","backup"))
        assert (backup/"COMPLETE").is_file() and not (backup/"raft.db").exists()
        if external:
            assert not (backup/"storage.cbor").exists() and not list((backup/"xorbs").glob("*.ref"))
            assert sum(p.stat().st_size for p in (backup/"xorbs").glob("*.xorb"))>=len(data)
        subprocess.run([hub,"restore",root/"restored",backup],check=True)
        subprocess.run([hub,"doctor",root/"restored"],check=True)
        run("sparse","add","player.gd")
        run("evict",pin)
        assert not list((root/"admin/.vcs/xorbs").glob("*.xorb"))
        run("offline","prepare","--stack")
        run("sparse","remove","player.gd")
        assert (root/"admin/ship.psd").read_bytes()==data
        run("unpin",pin)
        if replace:
            review("admin","replace-voter",str(first),"--fenced",fail=True)
            run("admin","replace-voter",str(first),fail=True)
            run("admin","replace-voter",str(leader),"--fenced",fail=True)
            other=next(i for i in running if i!=leader)
            run("admin","replace-voter",str(other),"--fenced",fail=True)
            # Simulate disk loss, with no original voter files available.
            shutil.rmtree(nodes[first])
            # Fail staging after retirement and restart both remaining voters.
            blocker=nodes[leader]/"replacements"
            blocker.write_text("simulate unavailable staging volume")
            run("admin","replace-voter",str(first),"--fenced",fail=True)
            converge()
            assert status(leader)["retiring"]==first and status(other)[f"voter{first}"]==0
            blocker.unlink()
            survivors=list(running)
            for i in survivors:stop(i)
            for i in survivors:start(i)
            leader=converge()
            assert status(leader)["retiring"]==first
            report=json.loads(run("admin","status","--json"))
            assert report["quorum_read"] and report["endpoints"]["https://"+endpoints[first]] is None
            assert all(r["retiring"]==first for r in report["endpoints"].values() if r)
            run("label","during-recovery")
            start_at=time.monotonic()
            if terrain:
                import concurrent.futures
                with concurrent.futures.ThreadPoolExecutor() as pool:
                    job=pool.submit(run,"admin","replace-voter",str(first),"--fenced")
                    while not job.done() and not list((nodes[leader]/"replacements").glob("*/STAGING")):
                        time.sleep(.01)
                    review("label","during-copy")
                    assert not job.done(),"write did not finish during live copy"
                    image=Path(job.result())
            else:
                image=Path(run("admin","replace-voter",str(first),"--fenced"))
            assert image.parent==nodes[leader].resolve()/"replacements" and (image/"cluster.cbor").exists()
            assert not (image/"COMPLETE").exists() and not (image/"STAGING").exists()
            assert status(leader)[f"voter{first}"]==first+width
            run("admin","replace-voter",str(first),"--fenced",fail=True)
            run("label","during-move")
            shutil.move(image,nodes[first])
            subprocess.run([hub,"doctor",nodes[first]],check=True)
            start(first)
            converge()
            assert status(first)["node"]==first+width
            report=json.loads(run("admin","status","--json"))
            assert report["quorum_read"] and len(report["endpoints"])==width
            assert all(r[f"voter{first}"]==first+width and not r["retiring"] and r["quorum"]==majority for r in report["endpoints"].values() if r)
            print("New voter caught up in %.2fs"%(time.monotonic()-start_at),flush=True)
            stop(leader)
            converge()
            run("label","after-repair")
            stop(first)
        else:
            stop(leader)
        assert len(running)==majority-1
        run("lock","isolated.psd",fail=True)
        start(first)
        converge()
        assert "isolated.psd" not in run("locks")
        start(leader)
        for i in missing:start(i)
        converge()
        assert len(running)==width
        for i in nodes:
            one="https://"+endpoints[i]
            path=f"checkout{i}"
            run("clone",one,dest=path)
            assert (root/path/"ship.psd").read_bytes()==data
            if terrain: assert digest(root/path/"terrain.tiff")==terrain_hash
            labels=run("labels",dest=path)
            assert "post-failover" in labels
            if replace:
                assert "during-recovery" in labels and "during-move" in labels and "after-repair" in labels
                if terrain:assert "during-copy" in labels
            run("review",top,dest=path)
            page=(root/path/".vcs/review.html").read_text()
            assert "Keep this speed" in page
            assert sorted(re.findall(r"(?:steady|election)-[0-9]+-[0-9]+",page))==sorted(expected)
        if rounds:print("Verified exactly once on all voters:",len(expected),"comments",flush=True)
        for i in list(running):stop(i)
        if external:
            # Simulate an existing version-1 pooled voter with intact references.
            old_db=sqlite3.connect(nodes[leader]/"raft.db")
            old_db.executescript("DROP TABLE pool_inventory; PRAGMA user_version=1;")
            old_db.close()
            subprocess.run([hub,"doctor",nodes[leader]],check=True)
            migrated=sqlite3.connect(nodes[leader]/"raft.db")
            assert migrated.execute("PRAGMA user_version").fetchone()==(2,)
            assert migrated.execute("SELECT count(*) FROM pool_inventory").fetchone()==(len(copies[0]),)
            migrated.close()
            print("Migrated version-1 pooled inventory",flush=True)
            # The two original storage servers contained complete copies.
            # Corrupt one replica and restore placement.
            up(1)
            packs=list((disk(1)/"packs").glob("*.xorb"))
            for file in packs:file.write_bytes(b"damaged")
            audit=[hub,"storage-check",nodes[leader]]
            failed=subprocess.run(audit,capture_output=True,text=True)
            assert failed.returncode and f"{len(copies[0])} below target, 0 unavailable" in failed.stdout,failed
            subprocess.run([hub,"storage-repair",nodes[leader]],check=True)
            subprocess.run(audit,check=True)
            for name,checksum in copies[0].items():
                assert sum(p.is_file() and digest(p)==checksum for p in (disk(i)/"packs"/name for i in stores))>=2
            print("Verified offline pack repair",flush=True)
            # Keep one trusted copy outside the live pool, corrupt all others.
            scan_seconds=2
            victim=next(iter(copies[0]))
            saved=root/"rescue"
            good=disk(2)/"packs"/victim
            good.rename(saved)
            for i in stores:
                target=disk(i)/"packs"/victim
                if target.exists():target.write_bytes(b"damaged")
        for i in nodes:start(i)
        elected=converge()
        if external:
            def wait_scan(member,field,value):
                deadline=time.monotonic()+(100 if terrain else 25)
                while time.monotonic()<deadline:
                    row=status(member)
                    if row.get(field)==value and row.get("storage_checked")==len(copies[0]):return row
                    time.sleep(.1)
                raise AssertionError(row)
            failed=wait_scan(elected,"storage_unavailable",1)
            assert failed["storage_degraded"]==1
            assert "1 unavailable" in run("admin","status")
            stop(elected)
            successor=converge()
            wait_scan(successor,"storage_unavailable",1)
            # Restore one source with only two storage endpoints reachable.
            down(1)
            saved.rename(good)
            stamp=good.stat().st_mtime_ns
            run("lock","healing.psd")
            healed=wait_scan(successor,"storage_degraded",0)
            assert healed["storage_repaired"]>=1
            assert healed["storage_degraded"]==0 and healed["storage_unavailable"]==0
            assert good.stat().st_mtime_ns==stamp
            assert sum(p.is_file() and digest(p)==copies[0][victim] for p in (disk(i)/"packs"/victim for i in stores))==2
            assert digest(disk(3)/"packs"/victim)==copies[0][victim]
            up(1)
            run("unlock","healing.psd")
            print("Automatic repair after election verified, healthy source unchanged",flush=True)
            # Expand with one voter offline. A retry is safe after an uncertain reply.
            old=root/"old-pool.cbor"
            shutil.copyfile(pooldir/"storage.cbor",old)
            subprocess.run([hub,"storage-add",pooldir,addresses[4]],check=True)
            expand=[hub,"storage-expand",nodes[successor],pooldir/"storage.cbor"]
            def rejected(cmd,reason):
                result=subprocess.run(cmd,capture_output=True,text=True,timeout=40)
                assert result.returncode and reason in result.stderr,result
            req=urllib.request.Request("https://"+endpoints[successor]+"/internal/storage-expand",data=b"unauthorized")
            try:
                urllib.request.urlopen(req,context=ctx,timeout=5)
                raise AssertionError("expansion endpoint accepted missing peer credentials")
            except urllib.error.HTTPError as e:
                assert e.code==403
            rejected(expand,"unreachable")
            assert status(successor)["storage_nodes"]==3
            up(4)
            with concurrent.futures.ThreadPoolExecutor() as executor:
                job=executor.submit(subprocess.run,expand,check=True,timeout=45)
                run("label","during-expansion")
                job.result()
            subprocess.run(expand,check=True,timeout=45)
            rejected([*expand[:-1],old],"only append")
            assert status(successor)["storage_nodes"]==4
            assert (nodes[elected]/"storage.cbor").read_bytes()==old.read_bytes()
            start(elected)
            converge()
            assert all(status(i)["storage_nodes"]==4 for i in nodes)
            row=wait_scan(successor,"storage_scanned_nodes",4)
            assert row["storage_degraded"]==0
            moved=[p for p in (disk(4)/"packs").glob("*.xorb")]
            assert all(digest(p)==copies[0][p.name] for p in moved)
            if len(copies[0])>=30:assert moved
            print("Online expansion verified, packs on fourth server",len(moved),flush=True)
            # Force an election and recover a stale cache from the committed log.
            stop(successor)
            replacement=converge()
            assert status(replacement)["storage_nodes"]==4
            assert "during-expansion" in run("labels")
            shutil.copyfile(old,nodes[successor]/"storage.cbor")
            start(successor)
            converge()
            assert all((n/"storage.cbor").read_bytes()==(pooldir/"storage.cbor").read_bytes() for n in nodes.values())
            assert all((pooldir/"storage.cbor").read_bytes() not in (n/"journal").read_bytes() for n in nodes.values())
            print("Storage configuration survived election, lagging voter and stale cache",flush=True)
            # Only the new server and one original server can take this write.
            run("clone",url,"--sparse","player.gd","extra.bin",dest="expanded")
            extra=hashlib.shake_256(b"after expansion").digest(1<<20)
            (root/"expanded/extra.bin").write_bytes(extra)
            run("track","extra.bin",dest="expanded")
            change=run("describe","Test expanded pool",dest="expanded")
            down(1)
            down(3)
            run("submit","--all",dest="expanded")
            added=[p for p in (disk(4)/"packs").glob("*.xorb") if p.name not in copies[0]]
            assert added and all(digest(p)==digest(disk(2)/"packs"/p.name) for p in added)
            # The fourth server is the only available source for the new asset.
            down(2)
            review("review",change,"../expanded-review")
            assert (root/"expanded-review/extra.bin").read_bytes()==extra
            print("Fresh binary submitted through fourth server and recovered from it alone",flush=True)
            # The only reachable storage server is also the drain source.
            before={p.name:digest(p) for p in (disk(4)/"packs").glob("*.xorb")}
            drain=[hub,"storage-drain",nodes[replacement],addresses[4]]
            rejected([*drain[:-1],"invalid.example:9443"],"unknown storage address")
            missing_ref=next((nodes[replacement]/"xorbs").glob("*.ref"))
            missing_ref.rename(root/"hidden-ref")
            subprocess.run(drain,check=True,timeout=45)
            subprocess.run(drain,check=True,timeout=45)
            rejected([*drain[:-1],addresses[1]],"another storage server")
            assert "Draining store4" in run("admin","status")
            def wait_pool(member,condition):
                end=time.monotonic()+(160 if terrain else 45)
                while time.monotonic()<end:
                    state=status(member)
                    if condition(state):return state
                    time.sleep(.1)
                raise AssertionError(state)
            wait_pool(replacement,lambda r:r.get("storage_failed")==1 and r["storage_draining"]==4)
            (root/"hidden-ref").rename(missing_ref)
            print("Missing pack reference blocked retirement",flush=True)
            incomplete=wait_pool(replacement,lambda r:r.get("storage_scanned_nodes")==3 and r.get("storage_degraded",0)>0)
            assert incomplete["storage_draining"]==4 and incomplete["storage_retired"]==0
            stop(replacement)
            taking_over=converge()
            assert status(taking_over)["storage_draining"]==4
            run("label","during-drain")
            # Read through the drain fallback with a fresh client store.
            run("review",change,"../fallback-preview",dest="direct-sparse")
            assert (root/"fallback-preview/extra.bin").read_bytes()==extra
            up(1)
            (root/"expanded/extra.bin").write_bytes(hashlib.shake_256(b"drain fence").digest(1<<20))
            run("submit","--all",dest="expanded",fail=True,reason="insufficient storage replicas")
            assert status(taking_over)["storage_draining"]==4
            print("One active server plus a draining server could not acknowledge an upload",flush=True)
            up(3)
            # Give the new leader enough destinations for the fresh binary.
            # Some original packs have their only intact source on store2.
            up(2)
            complete=wait_pool(taking_over,lambda r:r["storage_retired"]==1)
            assert complete["storage_draining"]==0 and complete["storage_nodes"]==3
            start(replacement)
            converge()
            assert all(status(i)["storage_retired"]==1 for i in nodes)
            assert before=={p.name:digest(p) for p in (disk(4)/"packs").glob("*.xorb")}
            down(4)
            subprocess.run(expand,check=True,timeout=45)
            assert all(status(i)["storage_nodes"]==3 for i in nodes)
            expected_packs={**copies[0],**{p.name:before[p.name] for p in added}}
            for name,checksum in expected_packs.items():
                assert sum(p.is_file() and digest(p)==checksum for p in (disk(i)/"packs"/name for i in stores))>=2
            run("clone",url,"--sparse","player.gd",dest="after-drain")
            run("review",change,"../drained-preview",dest="after-drain")
            assert (root/"drained-preview/extra.bin").read_bytes()==extra
            assert "during-drain" in run("labels")
            print("Storage drain survived leader loss and verified two remaining copies of",len(expected_packs),"packs",flush=True)
        assert "post-failover" in review("labels")
        assert "isolated.psd" not in run("locks")
        for i in list(running):stop(i)
        for node in nodes.values():
            db=sqlite3.connect(node/"raft.db")
            if external:
                config=(pooldir/"storage.cbor").read_bytes()
                assert db.execute("select count(*) from entries where instr(entry,?)",(config,)).fetchone()==(1,)
                config=(node/"storage.cbor").read_bytes()
                assert db.execute("select count(*) from active_pool p join entries e on p.idx=e.idx where instr(e.entry,?)",(config,)).fetchone()==(1,)
                assert db.execute("select count(*) from pool_inventory").fetchone()[0]==len(expected_packs)
                assert db.execute("select count(*) from packs").fetchone()[0]==0
                assert len(list((node/"xorbs").glob("*.ref")))==len(copies[0])+len(added)
                assert sum(p.stat().st_size for p in (node/"xorbs").glob("*.xorb")) < len(data)
            else:
                assert db.execute("select sum(bytes) from packs").fetchone()[0]>=len(data)
            logged=db.execute("select sum(length(entry)) from entries").fetchone()[0]
            print("Retained Raft entry bytes",logged,flush=True)
            if external:
                # Check for the actual VXRB container signature anywhere in
                # the log, and compare metadata size against the entire fixture.
                assert not db.execute("select count(*) from entries where instr(entry,x'565852420100')").fetchone()[0]
                assert logged<(len(data)+(terrain.stat().st_size if terrain else 0))//8
            else:
                assert logged<len(data)
            db.close()
            subprocess.run([hub,"doctor",node],check=True)
        assert len({(n/"journal").read_bytes() for n in nodes.values()})==1
        if external:
            # A missing inventory after upgrade is corruption, never an empty pool.
            check=nodes[next(i for i in nodes if i!=first)]
            damaged=sqlite3.connect(check/"raft.db")
            damaged.execute("DROP TABLE pool_inventory")
            damaged.commit()
            damaged.close()
            invalid=subprocess.run([hub,"doctor",check],capture_output=True,text=True)
            assert invalid.returncode and "missing pack inventory" in invalid.stderr,invalid
            print("Missing durable inventory rejected",flush=True)
        if replace:
            # Destructive fault injection is confined to the stopped, disposable fixture.
            db=sqlite3.connect(nodes[first]/"raft.db")
            db.execute("delete from membership")
            db.commit()
            db.close()
            assert subprocess.run([hub,"doctor",nodes[first]],capture_output=True).returncode!=0
            print("Missing durable membership rejected",flush=True)
        if terrain: print("Verified",terrain.stat().st_size,"terrain bytes through pull and all replicas")
        print("quorum, failover, binary replicas, minority refusal, restart and journal equality verified")
    finally:
        for i in list(running):stop(i)
        for i in list(stores):down(i)
