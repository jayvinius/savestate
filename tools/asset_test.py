"""Measure local pack growth on a painted TIFF. All edits use a temporary project."""
from pathlib import Path
import subprocess, shutil, tempfile, hashlib, sys, time
from PIL import Image
root=Path(__file__).resolve().parents[1]
vcs=root/'target/release/vcs'
asset=Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory() as d:
    project=Path(d)/'scene'
    project.mkdir()
    def command(*args):
        subprocess.run([vcs,*args],cwd=project,check=True)
    p=project/'source.tiff'
    shutil.copyfile(asset,p)
    def size():
        return sum(f.stat().st_size for f in (project/'.vcs/xorbs').glob('*.xorb'))
    command('init')
    command('track',p.name)
    command('describe','Terrain')
    initial=size()
    command('new','Paint shoreline')
    with Image.open(p) as im:
        im.load()
        im.paste((30,110,190,255),(2048,4096,2560,4608))
        im.save(p,compression='raw')
    updated=hashlib.sha256(p.read_bytes()).digest()
    command('stage','shoreline',p.name)
    command('shelve','shoreline')
    assert p.read_bytes()==asset.read_bytes()
    command('gc')
    command('unshelve','shoreline')
    assert hashlib.sha256(p.read_bytes()).digest()==updated
    command('stage','shoreline',p.name)
    command('capture','shoreline')
    added=size()-initial
    assert 0 < added < initial//5, added
    command('prev')
    assert p.read_bytes()==asset.read_bytes()
    command('next')
    assert hashlib.sha256(p.read_bytes()).digest()==updated
    print('TIFF bytes',p.stat().st_size,'base pack bytes',initial,'added pack bytes',added)
    start=time.monotonic()
    for i in range(10):
        command('workspace','add',str(Path(d)/str(i)))
    print('10 workspaces in',round(time.monotonic()-start,2),'s')
    with (Path(d)/'0'/p.name).open('r+b') as f:
        f.seek(1024)
        f.write(b'isolated')
    for i in range(1,10):
        assert hashlib.sha256((Path(d)/str(i)/p.name).read_bytes()).digest()==updated
    assert hashlib.sha256(p.read_bytes()).digest()==updated
    command('fsck')
