"""Measure re-review after changing the middle of a previously approved stack."""
import json
import os
from pathlib import Path
import re
import shutil
import socket
import ssl
import subprocess
import tempfile
import time
import urllib.request

binary = Path(__file__).resolve().parents[1]/"target/release"
server = binary/"vcs-server"
if not __debug__:
    raise SystemExit("Run without -O so assertions are checked")


def check_dock(work, binary, cert, key, expected, shown):
    """Use the real inbox and navigation in a throwaway copy of the Godot dock."""
    if not (work/"addons").exists():
        shutil.copytree(binary.parents[1]/"plugins/godot/addons",work/"addons")
        (work/"project.godot").write_text('''config_version=5
[application]
config/name="Stacksave return review"
[editor_plugins]
enabled=PackedStringArray("res://addons/stacksave/plugin.cfg")
''')
        plugin = work/"addons/stacksave/plugin.gd"
        plugin.write_text(plugin.read_text().replace('add_control_to_dock(DOCK_SLOT_RIGHT_BL, dock)',
            'add_control_to_dock(DOCK_SLOT_RIGHT_BL, dock)\n\treturn_review.call_deferred()')+r'''
func return_review() -> void:
	while busy:
		await get_tree().process_frame
	run(["inbox","--json"])
	while busy:
		await get_tree().process_frame
	assert(detail.get_child_count()==1, message.text)
	detail.get_child(0).pressed.emit()
	while busy:
		await get_tree().process_frame
	assert(detail.get_child_count()==103, message.text)
	var nav = detail.get_child(0)
	var menu = nav.get_child(0)
	var patch = detail.get_child(1)
	assert(menu.item_count==102 and menu.selected==0)
	assert("unit050.gd" in patch.text and "unit100.gd" in patch.text)
	var pending = OS.get_environment("TEST_PENDING").split(",")
	for i in range(1,101):
		assert(("Needs review" in menu.get_item_text(i)) == (str(i) in pending))
		assert(not detail.get_child(i+2).button_pressed)
	assert(nav.get_child(1).text=="Since last review")
	nav.get_child(1).pressed.emit()
	assert(menu.selected == 101)
	var shown = OS.get_environment("TEST_SHOWN").split(",")
	for i in range(1,101):
		assert((("Layer %d · " % i) in patch.text) == (str(i) in shown))
	assert(nav.get_child(2).text=="Next needing review")
	for entry in pending:
		var i = int(entry)
		nav.get_child(2).pressed.emit()
		assert(menu.selected==i)
		assert(not detail.get_child(i+2).button_pressed)
	nav.get_child(2).pressed.emit()
	assert(menu.selected==int(pending[0]))
	print("RETURN REVIEW VERIFIED")
	get_tree().quit()
''')
    env = dict(os.environ, STACKSAVE_BIN=str(binary/"vcs"), STACK_CA=str(cert), STACK_KEY=str(key),
               STACK_USER="reviewer", TEST_PENDING=",".join(map(str,expected)), TEST_SHOWN=",".join(map(str,shown)))
    run = subprocess.run([env["GODOT"],"--headless","--editor","--path",work,"--quit-after","1100"],
                         env=env,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,timeout=65,text=True)
    assert run.returncode==0 and "RETURN REVIEW VERIFIED" in run.stdout and "ERROR:" not in run.stdout,run.stdout[-2300:]


with tempfile.TemporaryDirectory(prefix="stacksave-rereview-") as tmp:
    root = Path(tmp)
    seed, cluster = root/"seed", root/"studio"
    voters = {}
    sockets = [socket.socket() for _ in range(3)]
    for s in sockets:
        s.bind(("127.0.0.1", 0))
    addresses = {i: "127.0.0.1:%d" % s.getsockname()[1] for i, s in enumerate(sockets, 1)}
    urls = ",".join("https://"+addr for addr in addresses.values())

    def hub(*args):
        subprocess.run([server, *args], check=True, stdout=subprocess.DEVNULL, timeout=60)

    def start(i):
        voters[i] = subprocess.Popen([server, "serve", cluster/f"node{i}"], stdout=subprocess.DEVNULL)

    def stop(i):
        p = voters.pop(i)
        assert p.poll() is None
        p.kill()
        p.wait(timeout=10)

    def converge():
        deadline = time.monotonic()+30
        while time.monotonic()<deadline:
            assert all(p.poll() is None for p in voters.values())
            try:
                rows = []
                for i in voters:
                    with urllib.request.urlopen("https://"+addresses[i]+"/cluster/status", context=ctx, timeout=1) as r:
                        rows.append(dict((k, int(v)) for k,v in (field.split("=") for field in r.read().decode().split())))
                if (rows[0]["leader"] in voters and rows[0]["applied"] and
                    all((r["leader"],r["applied"]) == (rows[0]["leader"],rows[0]["applied"]) for r in rows)):
                    return rows[0]["leader"]
            except OSError:
                pass
            time.sleep(.08)
        raise AssertionError("voters did not converge")

    def run(user, *args, reject=None):
        work = root/user
        work.mkdir(exist_ok=True)
        env = dict(os.environ, STACK_CA=str(cluster/"cert.pem"), STACK_USER=user,
                   STACK_KEY=str(seed/(user+".secret")))
        r = subprocess.run([binary/"vcs", *args], cwd=work, env=env, text=True,
                           capture_output=True, timeout=120)
        if reject:
            assert r.returncode and reject in r.stderr, (args, r.stderr[:240])
        else:
            assert not r.returncode, (args, r.stderr[:240])
        return r.stdout.strip()

    def author(*args, **kw):
        return run("admin",*args,**kw)

    def reviewer(*args, **kw):
        return run("reviewer",*args,**kw)

    def review():
        return json.loads(reviewer("review","--stack",tip,"--json"))

    def submit():
        token = author("show","--stack","--version").splitlines()[0]
        author("submit","--stack","--expect",token)
        return token

    try:
        hub("init", seed)
        hub("add-user", seed, "reviewer")
        hub("cluster-init", seed, cluster, *addresses.values())
        ctx = ssl.create_default_context(cafile=str(cluster/"cert.pem"))
        for s in sockets:
            s.close()
        for i in addresses:
            start(i)
        converge()
        author("clone",urls)
        reviewer("clone",urls)
        work = root/"admin"
        changes = []
        wanted = {}
        for i in range(1,101):
            path = "unit%03d.gd" % (50 if i==75 else i)
            if i == 75:
                text = wanted[path]+"\nconst BOOST = 75\n"
            else:
                text = f"extends Node\nconst SPEED = {i}\n"+''.join(
                    f"\nfunc step_{j}():\n    return SPEED + {j}\n" for j in range(20))
            (work/path).write_text(text)
            wanted[path] = text
            changes.append(author("record",f"Movement {i}","--",path))
        assert len(set(changes)) == 100
        tip = changes[-1]
        version = submit()
        baseline = review()
        assert [l["change"] for l in baseline["layers"]] == changes and not baseline["since_review"]
        assert "Approved 100" in reviewer("approve","--stack",tip,"--all","--expect",baseline["digest"])
        for case, path, text, expected, visible in [
            ("unrelated","credits.txt","Game team\n",[50],[50]),
            ("shared","unit050.gd",wanted["unit050.gd"].split("\nconst BOOST")[0].replace("SPEED = 50\n","SPEED = 150\n"),[50,75],[50,75]),
            ("policy",".stackpolicy","lock tiff\n",list(range(50,101)),[50])
        ]:
            author("edit", changes[49])
            (work/path).write_text(text)
            wanted[path] = text if case!="shared" else text+"\nconst BOOST = 75\n"
            author("snapshot")
            author("edit", tip)
            assert (work/path).read_text()==wanted[path], case
            author("submit","--stack","--expect",version,reject="saved stack changed")
            version = submit()
            if case=="shared":
                failed = converge()
                stop(failed)
                assert converge()!=failed
            old = baseline["digest"]
            reviewer("approve","--stack",tip,"--all","--expect",old,reject="stack changed")
            author("land","--expect",version,reject="approval required")
            start_at = time.monotonic()
            stack = review()
            review_ms = round(1000*(time.monotonic()-start_at),2)
            layers = stack["layers"]
            assert [l["change"] for l in layers]==changes and stack["digest"]!=old
            rewritten = [n for n,(a,b) in enumerate(zip(baseline["layers"],layers),1) if a["revision"]!=b["revision"]]
            assert rewritten == list(range(50,101)), rewritten
            pending = [n for n,l in enumerate(layers,1) if not l["approved"]]
            carried = [n for n,l in enumerate(layers,1) if l["carried"]]
            assert pending==expected, (case,pending)
            assert carried==[n for n in rewritten if n not in expected], (case,carried)
            since = stack["since_review"]
            shown = [int(n) for n in re.findall(r"^Layer (\d+) · ",since,re.MULTILINE)]
            assert shown==visible and path in since, (case,shown,since[:250])
            if case=="shared":
                assert "Parent changed on unit050.gd" in since and "SPEED = 150" in since
            assert review()["since_review"]==since
            assert since.strip() in reviewer("review","--stack",tip,"--since-last")
            reviewer("approve","--stack",tip,"--all","--expect",old,reject="review was replaced")
            if os.getenv("GODOT"):
                check_dock(root/"reviewer", binary, cluster/"cert.pem", seed/"reviewer.secret", expected, visible)
            token = stack["digest"]
            reviewer("approve","--stack",tip,"--layers","50","--expect",token)
            if len(expected)>1:
                author("land","--expect",version,reject="approval required")
                rest = "75" if case=="shared" else "51-100"
                reviewer("approve","--stack",tip,"--layers",rest,"--expect",token)
            baseline = review()
            assert all(l["approved"] for l in baseline["layers"])
            if case=="shared":
                start(failed)
                converge()
            print(json.dumps(dict(case=case, rewritten=len(rewritten), carried=len(carried),
                       pending=pending, displayed=shown, review_ms=review_ms,
                       combined_bytes=len(stack["combined"].encode()), since_bytes=len(since.encode()),
                       leader_loss=case=="shared", godot=bool(os.getenv("GODOT")))),flush=True)
        assert "landed 100" in author("land","--expect",version)
        if os.getenv("GODOT"):
            # The temporary dock project is an untracked edit in an initially
            # empty clone. Confirm pull protects it and remove only test inputs.
            project = root/"reviewer"
            plugin = project/"addons/stacksave/plugin.gd"
            before = plugin.read_bytes()
            reviewer("pull",reject="snapshot dirty files first")
            assert plugin.read_bytes()==before
            shutil.rmtree(project/"addons")
            (project/"project.godot").unlink()
        reviewer("pull")
        assert len(reviewer("history").splitlines())==100
        assert len(wanted)==101
        for path,text in wanted.items():
            assert (root/"reviewer"/path).read_bytes()==text.encode(), path
        converge()
        for i in addresses:
            stop(i)
        for i in addresses:
            hub("doctor",cluster/f"node{i}")
        assert len({(cluster/f"node{i}/journal").read_bytes() for i in addresses})==1
        print(json.dumps(dict(landed=100,verified_files=len(wanted),matching_journals=3)),flush=True)
    finally:
        for p in voters.values():
            p.terminate()
            p.wait(timeout=10)
        for s in sockets:
            s.close()
