"""Publish, independently review and land a 100-change stack through the CLI."""
from pathlib import Path
import json, os, socket, subprocess, tempfile, time

binary = Path(__file__).resolve().parents[1]/'target/release'
with tempfile.TemporaryDirectory(prefix="stack-load-") as tmp:
    root = Path(tmp)
    hub = root/'hub'
    server = binary/'vcs-server'
    subprocess.run([server,'init',hub],check=True)
    subprocess.run([server,'add-user',hub,'artist'],check=True)
    with socket.socket() as sock:
        sock.bind(('127.0.0.1',0))
        addr = sock.getsockname()
    host = '%s:%s'%addr
    proc = subprocess.Popen([server,'serve',hub,host])
    try:
        for _ in range(150):
            try:
                socket.create_connection(addr, timeout=.1).close()
                break
            except OSError:
                time.sleep(.05)
        def cli(user,*args):
            path = root/user
            path.mkdir(exist_ok=True)
            env = dict(os.environ,STACK_CA=str(hub/'cert.pem'),STACK_KEY=str(hub/(user+'.secret')),STACK_USER=user)
            return subprocess.check_output([binary/'vcs',*args],env=env,cwd=path,text=True,timeout=180)
        for user in ['admin','artist']:
            cli(user,'clone','https://'+host)
        assets=int(os.getenv('STACK_ASSETS',0))
        functions=int(os.getenv('STACK_FUNCTIONS',0))
        helpers=''.join(f'\nfunc velocity_{i}(delta: float) -> float:\n    return WORLD_REVISION * delta * {i+1}.0\n' for i in range(functions))
        script = root/'admin/world.gd'
        if assets:
            for j in range(assets):
                path=root/'admin/world'/f'zone_{j//100:04}'/f'cell_{j:06}.tres'
                if j%100==0:path.parent.mkdir(parents=True)
                path.write_text(f'[gd_resource type="StandardMaterial3D" format=3]\n[resource]\nresource_name = "Cell{j}"\n')
            script.write_text('extends Node\nconst WORLD_REVISION = 0\n'+helpers)
            base=cli('admin','record','Seed world').strip()
            cli('admin','submit','--stack')
            cli('artist','review',base)
            cli('artist','approve',base)
            cli('admin','land')
            cli('artist','pull')
            assert len(list((root/'artist/world').rglob('*.tres')))==assets
            dirty=path
            saved=dirty.read_bytes()
            dirty.write_text('unpublished material edit')
        def pack_names():return set((root/'admin/.vcs/xorbs').glob("*.xorb"))
        initial=pack_names()
        start = time.monotonic()
        for i in range(1,101):
            if not assets and not functions and i>1:
                cli('admin','new','Tune world %d'%i)
            script.write_text('extends Node\nconst WORLD_REVISION = %d\n'%i+helpers)
            if assets or functions:cli('admin','record','Tune world %d'%i,'--','world.gd')
        if not assets and not functions:cli('admin','snapshot')
        layers = json.loads(cli('admin','layers'))[1:]
        assert len(layers)==100
        print("100 local layers %.2fs"%(time.monotonic()-start),flush=True)
        version=cli('admin','show','--stack','--version').splitlines()[0]
        if functions==128:assert pack_names()==initial
        print(cli('admin','submit','--stack','--expect',version),flush=True)
        if functions==128:
            assert len(pack_names()-initial)==1
            print("100 journaled script edits consolidated into one pack for submission",flush=True)
        tip=layers[-1]['change']
        review_start=time.monotonic()
        review=cli('artist','review','--stack',tip)
        for i,layer in enumerate(layers,1):
            assert layer['change'] in review and ('+const WORLD_REVISION = %d\n'%i) in review
        print("Review 100 patches %.3fs"%(time.monotonic()-review_start),flush=True)
        assert 'Approved 100' in cli('artist','approve','--stack',tip,'--all')
        assert 'landed 100' in cli('admin','land','--expect',version)
        cli('artist','pull')
        assert script.read_bytes()==(root/'artist/world.gd').read_bytes()
        assert len(cli('artist','history','world.gd').splitlines())==100+int(bool(assets))
        if assets:
            assert dirty.read_text()=='unpublished material edit'
            assert (root/'artist'/dirty.relative_to(root/'admin')).read_bytes()==saved
            assert len(list((root/'artist/world').rglob('*.tres')))==assets
            print('Verified private edits stayed local across',assets,'tracked resources')
        print("100 layers approved together, land and pull verified in %.2fs total"%(time.monotonic()-start))
    finally:
        proc.terminate()
        proc.wait(timeout=30)
