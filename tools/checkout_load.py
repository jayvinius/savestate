"""Check cold restore and removal of a tree of distinct small Godot assets."""
from pathlib import Path
import json, os, subprocess, sys, tempfile, time

count=int(sys.argv[1]) if len(sys.argv)>1 else 1000
binary=Path(os.environ.get('STACKSAVE_BIN',Path(__file__).resolve().parents[1]/'target/release/vcs')).resolve()
with tempfile.TemporaryDirectory() as tmp:
    root=Path(tmp)
    def run(*args):
        subprocess.run([binary,*args],cwd=root,check=True,stdout=subprocess.DEVNULL,timeout=600)
    run('init')
    files={}
    for i in range(count):
        path=root/'world'/f'zone_{i//100:04}'/f'cell_{i:06}.tres'
        path.parent.mkdir(exist_ok=True,parents=True)
        files[path]=f'[gd_resource type="StandardMaterial3D" format=3]\n[resource]\nresource_name = "Cell{i}"\n'.encode()
        path.write_bytes(files[path])
    run('record','World')
    for path in files:path.unlink()
    run('record','Remove world')
    def measure(command):
        start=time.perf_counter()
        run(command)
        return round(time.perf_counter()-start,3)
    restore=measure('prev')
    assert all(p.read_bytes()==b for p,b in files.items())
    remove=measure('next')
    assert not any(p.exists() for p in files)
    print(json.dumps(dict(files=count,restore_s=restore,remove_s=remove)),flush=True)
