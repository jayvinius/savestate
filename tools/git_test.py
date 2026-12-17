from git_bridge import git,vcs,import_git,export_git
from pathlib import Path
import hashlib,json,os,tempfile
with tempfile.TemporaryDirectory() as tmp:
    src,checkout,out=[Path(tmp)/n for n in ('src','checkout','out')]
    src.mkdir()
    git(src,'init','--initial-branch=main')
    payload=bytes(range(256))*4096
    oid=hashlib.sha256(payload).hexdigest()
    obj=src/'.git/lfs/objects'/oid[:2]/oid[2:4]/oid
    obj.parent.mkdir(parents=True)
    obj.write_bytes(payload)
    (src/'art.bin').write_bytes(f'version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {len(payload)}\n'.encode())
    def commit(msg):
        git(src,'add','-A')
        git(src,'-c','user.name=Demo','-c','user.email=demo@example.org','commit','-m',msg)
    commit('Art')
    (src/'play game').write_bytes(b'game')
    (src/'play game').chmod(0o755)
    commit('Game')
    import_git(src,checkout)
    assert (checkout/'art.bin').read_bytes()==payload
    export_git(checkout,out)
    assert git(out,'show','main:art.bin')==payload
    assert git(out,'show','main:play game')==b'game'
    assert git(out,'log','--format=%s').splitlines()==[b'Game',b'Art']
    if os.name=='posix':
        assert git(out,'ls-tree','main','play game').startswith(b'100755')
    layers=json.loads(vcs(checkout,'layers'))
    vcs(checkout,'reorder',layers[2]['change'],'1')
    assert not (checkout/'art.bin').exists()
    vcs(checkout,'next')
    assert (checkout/'art.bin').read_bytes()==payload
    print('Git/LFS round trip and independent layer reorder passed')
