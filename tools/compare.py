"""Measure CLI creation and reading of the same ordered series of Godot patches.
External tools come from PATH or target/baselines. No network service required.
"""
from pathlib import Path
import json, os, re, shutil, socket, statistics, subprocess, sys, tempfile, time

target = Path(__file__).resolve().parents[1]/'target'
assets=int(os.getenv('STACK_ASSETS',0))
functions=int(os.getenv('STACK_FUNCTIONS',0))
assert 0<=functions<=10000
# Grow a real text file beyond the inline threshold without changing the
# logical edit or how the four tools select the file.
helpers=''.join(f'\nfunc velocity_{i}(delta: float) -> float:\n    return SPEED * delta * {i+1}.0\n' for i in range(functions))
count = int(sys.argv[1]) if len(sys.argv)>1 else 20
assert 1 <= count <= 200 and 0 <= assets <= 1000000

def binary(name):
    if name=='vcs' and os.environ.get('STACKSAVE_BIN'):return os.environ['STACKSAVE_BIN']
    local = target/('release' if name=='vcs' else 'baselines')/name
    return str(local) if local.exists() else shutil.which(name) or name

def bench(name, root):
    label=name
    session=None
    if name in ("vcs-session","vcs-scan"):name="vcs"
    home = root/'home'
    work = root/'game'
    home.mkdir()
    work.mkdir()
    env = dict(os.environ, HOME=str(home), PWD=str(work), GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull,
               GIT_AUTHOR_NAME='Studio', GIT_AUTHOR_EMAIL='dev@example.test',
               GIT_COMMITTER_NAME='Studio', GIT_COMMITTER_EMAIL='dev@example.test',
               P4USER='dev', P4CLIENT='studio', P4CONFIG='unused', P4ENVIRO=str(home/'p4env'))
    def run(*args, stdin=None):
        r=subprocess.run([binary(name),*args],env=env,cwd=work,text=True,input=stdin,
                         stdout=subprocess.PIPE,stderr=subprocess.STDOUT,timeout=60)
        if r.returncode: raise RuntimeError((args,r.stdout[:512]))
        return r.stdout
    file='player.gd'
    server=None
    ids=[]
    elapsed=[]
    try:
        if name=='p4':
            with socket.socket() as sock:
                sock.bind(('127.0.0.1',0))
                env['P4PORT']='127.0.0.1:%d'%sock.getsockname()[1]
            server=subprocess.Popen([binary('p4d'),'-r',str(home),'-p',env['P4PORT'],'-L',str(home/'log')],
                                    cwd=home,env=env,stdout=subprocess.DEVNULL)
            for _ in range(100):
                try:
                    run('info')
                    break
                except RuntimeError: time.sleep(.05)
            import secrets
            password=secrets.token_hex(18)+'Az7!'
            run('passwd',stdin=password+'\n'+password+'\n')
            env['P4TICKETS']=str(home/'tickets')
            run('login',stdin=password+'\n')
            run('client','-i',stdin=f'Client: studio\nRoot: {work}\nView:\n\t//depot/... //studio/...\n')
        elif name=='lore':
            run('repository','create','--offline','game')
        else:
            run('init')
        for j in range(assets):
            path=work/'world'/f'zone_{j//100:04}'/f'cell_{j:06}.tres'
            if j%100==0:path.parent.mkdir(parents=True)
            path.write_text(f'[gd_resource type="StandardMaterial3D" format=3]\n[resource]\nresource_name = "Cell{j}"\n')
        for i in range(count+1):
            msg=f'Tune movement {i}'
            text=f'extends Node\nconst SPEED = {i:04}\n'
            text+=helpers
            before=time.perf_counter()
            if name=='p4' and i: run('edit',file)
            (work/file).write_text(text)
            if name=='git':
                if not i:
                    run('add','.')
                    run('commit','-qm',msg)
                else: run('commit','-qm',msg,'--',file)
            elif name=='lore':
                run('stage',file) if i or not assets else run('stage','--scan','.')
                output=run('commit',msg)
                ids.append(re.search(r'Signature\s*:\s*([a-f0-9]+)',output)[1])
            elif name=='p4':
                if not i: run('add','...' if assets else file)
                output=run('submit','-d',msg)
                ids.append(re.search(r'Change (\d+) submitted',output)[1])
            else:
                paths=['--',file] if i and label!='vcs-scan' else []
                if label=='vcs-session' and i:
                    if not session:
                        session=subprocess.Popen([binary(name),'record','--stdin',*paths],cwd=work,env=env,
                            text=True,stdin=subprocess.PIPE,stdout=subprocess.PIPE)
                    session.stdin.write(json.dumps(msg)+'\n')
                    session.stdin.flush()
                    key=session.stdout.readline().strip()
                    assert len(key)==32
                    ids.append(key)
                else:
                    ids.append(run('record',msg,*paths).strip())
            if not i and assets and name=='vcs':run('checkpoint')
            if i: elapsed.append(time.perf_counter()-before)
        before=time.perf_counter()
        if name=='git':
            patches=run('log','--reverse','-p',f'HEAD~{count}..HEAD')
        elif name=='vcs':
            patches=run('show','--stack','--from','2')
        elif name=='lore':
            patches=''.join(run('diff','--source',a,'--target',b,file) for a,b in zip(ids,ids[1:]))
        else:
            patches=run('describe','-du',*ids[1:])
        read=time.perf_counter()-before
        for i in range(1,count+1):
            assert f'+const SPEED = {i:04}' in patches and f'-const SPEED = {i-1:04}' in patches, patches[:450]
        assert (work/file).read_text()==text
        assert re.findall(r'^\+const SPEED = (\d+)',patches,re.M)==[f'{i:04}' for i in range(1,count+1)],label
        # Verify the actual base revision, outside the timed region. A clean
        # working tree alone does not prove an asset entered the repository.
        if assets:
            if name=='git': inventory=run('ls-tree','-r','--name-only','HEAD')
            elif name=='vcs':inventory=run('show',ids[0])
            elif name=='lore':inventory=run('revision','info',ids[0],'--delta')
            else:inventory=run('files','//depot/...')
            found=set(re.findall(r'world/zone_[0-9]+/cell_[0-9]+[.]tres',inventory))
            wanted={f'world/zone_{j//100:04}/cell_{j:06}.tres' for j in range(assets)}
            assert found==wanted,(label,len(found),len(wanted),inventory[:150])
        print(json.dumps(dict(tool=label,assets=assets,steps=count,script_bytes=len(text.encode()),functions=functions,create_ms=round(sum(elapsed)*1000,2),
              median_ms=round(statistics.median(elapsed)*1000,2),read_ms=round(read*1000,2))),flush=True)
    finally:
        if session:
            session.stdin.close()
            assert session.wait(timeout=15)==0
        if server:
            server.terminate()
            server.wait(timeout=15)

for name in sys.argv[2:] or ['git','vcs','vcs-session','lore','p4']:
    with tempfile.TemporaryDirectory() as tmp:
        bench(name,Path(tmp).resolve())
