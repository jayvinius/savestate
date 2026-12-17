"""Regression checks for history rewriting, multiple workspaces and recovery."""
import subprocess
import tempfile
from pathlib import Path

vcs=Path(__file__).resolve().parents[1]/'target/release/vcs'
def cli(root,*args,fail=False):
    result=subprocess.run([vcs,'-C',root,*args],capture_output=True,text=True)
    if bool(result.returncode)!=fail:
        raise AssertionError((args,result.stdout,result.stderr))
    return result.stdout.strip()

with tempfile.TemporaryDirectory() as tmp:
    root=Path(tmp)/'main'
    root.mkdir()
    def a(*args,**kw):return cli(root,*args,**kw)
    a('init')
    one,two=root/'first',root/'second'
    one.write_text('first')
    two.write_text('second')
    a('describe','First')
    a('split','second')
    a('prev')
    assert one.exists() and not two.exists()
    a('next')
    one.write_text('absorbed')
    a('absorb')
    a('prev')
    assert one.read_text()=='absorbed'
    a('next')
    a('squash')
    a('undo')
    a('prev')
    assert not two.exists()
    a('next')
    a('new','--before')
    assert not two.exists()
    a('next')
    assert two.read_text()=='second'
    assert a('op','log')
    a('workspace','add','../art')
    art=root.parent/'art'
    assert cli(art,'status')==''
    one.write_text('changed in main')
    a('snapshot')
    a('workspace','update-stale','../art')
    assert (art/'first').read_text()==one.read_text()
    (art/'second').write_bytes(b'\0'+bytes(range(256))*5000)
    cli(art,'snapshot')
    a('workspace','update-stale','../art',fail=True)
    a('gc')
    cli(art,'fsck')
    assert two.read_text()=='second'
    cli(art,'prev')
    cli(art,'next')
    assert (art/'second').stat().st_size==1280001
    a('sparse','add','first')
    assert not two.exists()
    two.write_text('unsaved')
    a('sparse','remove','first',fail=True)
    assert two.read_text()=='unsaved'
    two.unlink()
    a('sparse','remove','first')
    before=a('log')
    with (root/'.vcs/journal').open('ab') as f:f.write(b'VCJ')
    assert a('log')==before
    a('fsck','--rebuild-index')
    print('local stack, workspace, checkout protection and recovery passed')

with tempfile.TemporaryDirectory() as tmp:
    root=Path(tmp)
    def run(*args,**kw):return cli(root,*args,**kw)
    import json
    run('init')
    script=root/'player.gd'
    script.write_bytes(b'a\r\nb\r\nc\r\nd')
    run('snapshot')
    script.write_bytes(b'A\r\nb\r\nc\r\nD')
    def hunks():return json.loads(run('hunks',script.name))
    data=hunks()
    assert len(data['hunks'])==2,data
    run('stage','motion','--hunks',data['token']+':1',script.name)
    run('submit',fail=True)
    run('shelve','motion')
    assert script.read_bytes()==b'a\r\nb\r\nc\r\nD'
    run('stage','motion','--hunks',data['token']+':1',script.name,fail=True)
    run('unshelve','motion')
    assert script.read_bytes()==b'A\r\nb\r\nc\r\nD'
    run('drop-shelf','motion')
    run('stage','motion','--hunks',data['token']+':2',script.name)
    run('change','tuning')
    run('move','tuning',script.name)
    run('capture','tuning')
    assert 'M player.gd' in run('status')
    run('restore',script.name)
    assert script.read_bytes()==b'a\r\nb\r\nc\r\nD'
    script.write_bytes(b'prepend\na\r\nc\r\nD\nappend')
    data=hunks()
    run('stage','all','--hunks',data['token']+':'+','.join(str(i+1) for i in range(len(data['hunks']))),script.name)
    run('capture','all')
    assert not run('status')
    art=root/'large.bin'
    payload=bytes(range(256))*8192
    art.write_bytes(payload)
    run('stage','art',art.name)
    run('shelve','art')
    assert not art.exists()
    run('gc')
    art.write_bytes(b'diverged')
    run('unshelve','art',fail=True)
    assert art.read_bytes()==b'diverged'
    art.unlink()
    run('unshelve','art')
    assert art.read_bytes()==payload
    script.unlink()
    run('stage','remove',script.name)
    run('shelve','remove')
    assert script.exists()
    run('unshelve','remove')
    assert not script.exists()
    print('Changelists, hunks, shelves and GC verified')

with tempfile.TemporaryDirectory() as tmp:
    root=Path(tmp)
    def run(*args,**kw):return cli(root,*args,**kw)
    run('init')
    (root/'.vcsignore').write_text('build/\n*.tmp\n!keep.tmp\n')
    (root/'build').mkdir()
    (root/'build/out').write_text('build')
    (root/'secret.tmp').write_text('no')
    (root/'keep.tmp').write_text('yes')
    assert 'keep.tmp' in run('status') and 'secret' not in run('status') and 'build' not in run('status')
    file=root/'hero'
    file.write_text('base')
    run('describe','Base')
    run('tag','release')
    run('tag','release',fail=True)
    run('branch','prototype')
    run('new','Change hero')
    file.write_text('prototype')
    run('snapshot')
    rev=run('history','--local','hero').split()[0]
    run('switch','default')
    assert file.read_text()=='base'
    run('gc')
    run('cherry-pick',rev)
    assert file.read_text()=='prototype'
    run('undo')
    assert file.read_text()=='base'
    run('redo')
    assert file.read_text()=='prototype'
    run('revert',rev)
    assert file.read_text()=='base'
    run('switch','prototype')
    file.write_text('private work')
    shelf=run('restore','hero','--from','release').split()[-1]
    assert file.read_text()=='base'
    run('unshelve',shelf)
    assert file.read_text()=='private work'
    run('fsck')
    print('Ignore rules, branch, tag, pick/revert, redo and restore backup passed')

with tempfile.TemporaryDirectory() as tmp:
    root=Path(tmp)
    def v(*args,**kw):return cli(root,*args,**kw)
    v('init')
    main=root/'room.tscn'
    main.write_text('[gd_scene format=3]\n[ext_resource path="res://art.png" type="Texture2D" id="1"]\n')
    (root/'art.png').write_bytes(bytes(range(256))*100)
    (root/'art.png.import').write_text('source_file="res://art.png"')
    (root/'other').write_text('keep')
    v('stage','art','art.png')
    assert 'art.png.import' in v('staged','art')
    v('move','paint','art.png')
    assert 'art.png.import' in v('staged','paint')
    v('unstage','art.png')
    v('snapshot')
    assert set(v('dependencies','res://room.tscn').splitlines())=={'art.png','art.png.import','room.tscn'}
    v('focus','room.tscn')
    assert not (root/'other').exists()
    before=(root/'.vcs/journal').stat().st_size
    v('checkpoint')
    assert (root/'.vcs/journal').stat().st_size<before
    v('undo')
    assert (root/'other').read_text()=='keep'
    v('fsck','--deep')
    print('Sidecars, scene closure, checkpoint recovery and deep scan passed')

with tempfile.TemporaryDirectory() as tmp:
    root=Path(tmp)
    def run(*args,**kw):return cli(root,*args,**kw)
    run('init')
    file=root/'player.gd'
    file.write_text('extends Node\n')
    first=run('record','Initial scene')
    run('record','Empty',fail=True)
    file.write_text('extends Node\nconst SPEED = 20\n')
    second=run('record','Movement')
    file.unlink()
    third=run('record','Delete')
    assert [row['change'] for row in json.loads(run('layers'))[1:]]==[first,second,third]
    patches=run('show','--stack')
    assert '+const SPEED = 20' in patches and '-const SPEED = 20' in patches
    run('undo')
    assert 'SPEED' in file.read_text()
    run('redo')
    assert not file.exists()
    run('checkpoint')
    assert patches==run('show','--stack')
    print('tip journal, deletion, undo, redo and checkpoint verified')

with tempfile.TemporaryDirectory() as tmp:
    root=Path(tmp)
    cli(root,'init')
    with subprocess.Popen([vcs,'record','--stdin'],cwd=root,text=True,stdin=subprocess.PIPE,stdout=subprocess.PIPE) as session:
        for i in range(3):
            (root/'player.gd').write_text(f'const SPEED = {i}\n')
            session.stdin.write(json.dumps(f'Layer {i}')+'\n')
            session.stdin.flush()
            key=session.stdout.readline().strip()
            assert key and key==json.loads(cli(root,'layers'))[-1]['change']
        session.stdin.close()
        assert session.wait(timeout=5)==0
    print('persistent editor record receipts verified by independent processes')

with tempfile.TemporaryDirectory() as tmp:
    root=Path(tmp)
    def run(*args,**kw):return cli(root,*args,**kw)
    run('init')
    for path in ('a.gd','b.gd','old.gd'):
        (root/path).write_text('original\n')
    (root/'.vcsignore').write_text('*.tmp\n')
    run('record','base')
    (root/'a.gd').write_text('edited\n')
    (root/'b.gd').write_text('still private\n')
    (root/'old.gd').unlink()
    (root/'ignored.tmp').write_text('private\n')
    for paths in [[],['a.gd','missing'],['a.gd','A.gd'],['../escape'],['ignored.tmp'],['.vcs/journal']]:
        run('record','reject','--',*paths,fail=True)
    assert len(json.loads(run('layers')))==2
    run('record','script','--','a.gd','old.gd')
    patch=run('show','--stack','--from','2')
    assert '+edited' in patch and 'old.gd' in patch and 'b.gd' not in patch
    assert run('status')=='M b.gd'
    run('record','unchanged','--','a.gd',fail=True)
    run('checkpoint')
    assert run('show','--stack','--from','2')==patch
    assert (root/'b.gd').read_text()=='still private\n'
    print('selected record preserved unrelated edits and rejected unsafe or empty selections')

with tempfile.TemporaryDirectory() as tmp:
    root=Path(tmp)
    cli(root,'init')
    cli(root,'sparse','add','player.gd')
    (root/'extra.bin').write_bytes(b'asset')
    for action,expected in [(['track','extra.bin'],'vcs sparse add'),(['snapshot'],'sparse checkout excluded')]:
        r=subprocess.run([vcs,'-C',root,*action],text=True,capture_output=True)
        assert bool(r.returncode)==(action[0]=='track') and expected in r.stderr and 'extra.bin' in r.stderr,r
    cli(root,'sparse','add','extra.bin')
    cli(root,'track','extra.bin')
    assert (root/'extra.bin').read_bytes()==b'asset'
    print('Sparse exclusion warning and explicit tracking verified')

with tempfile.TemporaryDirectory() as tmp:
    root=Path(tmp)
    def a(*args,**kw):return cli(root,*args,**kw)
    a("init")
    file=root/"player.gd"
    other=root/"hidden.gd"
    data="extends Node\n"+"# helper\n"*1300
    file.write_text(data)
    other.write_text("private\n")
    (root/"remove.gd").write_text("remove me\n")
    a("record","Base")
    (root/"remove.gd").unlink()
    file.write_text(data+"const SPEED = 10\n")
    other.write_text("unrelated\n")
    paths=["player.gd","remove.gd"]
    def preview():return json.loads(a("record-preview","--",*paths))
    draft=preview()
    assert "+const SPEED = 10" in draft["patch"] and "-remove me" in draft["patch"] and "hidden" not in draft["patch"]
    assert not list((root/".vcs/xorbs").glob("*.xorb"))
    def record(token,*files,fail=True):
        return a("record","--expect",token,"Change speed","--",*files,fail=fail)
    record(draft["digest"],"player.gd")
    file.write_text(data+"const SPEED = 11\n")
    record(draft["digest"],*paths)
    assert len(json.loads(a("layers")))==2
    draft=preview()
    a("record","Unrelated tip","--","hidden.gd")
    record(draft["digest"],*paths)
    draft=preview()
    other.write_text("private again\n")
    key=record(draft["digest"],*paths,fail=False)
    assert "+const SPEED = 11" in a("show",key)
    assert a("status")=="M hidden.gd"
    assert not list((root/".vcs/xorbs").glob("*.xorb"))
    a("fsck","--rebuild-index")
    assert len(list((root/".vcs/xorbs").glob("*.xorb")))==1
    a("checkpoint")
    assert "+const SPEED = 11" in a("show",key)
    a("stage","Later","hidden.gd")
    a("record-preview","--","hidden.gd",fail=True)
    print("Preview rejected changed selection, file, staged work and stale stack")
