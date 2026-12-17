"""Black-box, two-identity integration gate. Pass a snapshotted fixture to test large sync."""
from pathlib import Path
import hashlib, os, socket, subprocess, sys, tempfile, time, struct, json

BIN = Path(__file__).resolve().parents[1]/'target/release'
VCS, HUB = BIN/'vcs', BIN/'vcs-server'

def run(*args, cwd=None, fail=False, user='admin'):
    env=dict(os.environ,STACK_CA=str(hub/'cert.pem'),STACK_KEY=str(hub/(user+'.secret')),STACK_USER=user)
    p=subprocess.run(args,cwd=cwd,env=env,capture_output=True,text=True,timeout=600)
    if bool(p.returncode)!=fail:
        raise RuntimeError((args,p.returncode,p.stdout,p.stderr))
    print(user, *args[1:], p.stdout.strip()[:175] if not fail else p.stderr.strip()[:175],flush=True)
    return p.stdout.strip()

def psd():
    # Flattened uncompressed RGB document with separate 8-bit channel planes.
    header=struct.pack(">4sH6xHIIHHIIIH",b"8BPS",1,3,1024,1024,8,3,0,0,0,0)
    rgb=hashlib.shake_256(b"stacksave PSD source").digest(3*1024**2)
    return header+rgb

def first_chunk(b):
    gear=json.loads((BIN.parents[1]/'vectors/v1.json').read_text())['gear']
    fp=0
    for i in range(16384,1048576):
        fp=((fp<<1)+gear[b[i]]) & (2**64-1)
        mask = 0x3590703530000 if i<65536 else 0xd90003530000
        if not fp & mask: return b[:i]
    return b[:1048576]

def sha(p):
    d=hashlib.sha256()
    with p.open('rb') as f:
        for block in iter(lambda:f.read(1<<20),b''):
            d.update(block)
    return d.digest()

with tempfile.TemporaryDirectory(prefix='stacksave-') as tmp:
    root=Path(tmp)
    hub=root/'hub'
    alice=root/'alice'
    bob=root/'bob'
    alice.mkdir()
    bob.mkdir()
    run(HUB,'init',hub)
    run(HUB,'add-user',hub,'bob')
    run(HUB,'add-user',hub,'ci')
    with socket.socket() as sock:
        sock.bind(('127.0.0.1',0))
        addr=sock.getsockname()
    url='https://127.0.0.1:'+str(addr[1])
    server=subprocess.Popen([HUB,'serve',hub,'127.0.0.1:'+str(addr[1])])
    try:
        for _ in range(100):
            try:
                socket.create_connection(addr,timeout=.1).close()
                break
            except OSError:
                time.sleep(.05)
        def a(*args,**kw):return run(VCS,*args,cwd=alice,**kw)
        def b(*args,**kw):return run(VCS,*args,cwd=bob,user='bob',**kw)
        a('init')
        a('remote',url)
        b('clone',url)
        a('lock','ship.psd')
        b('lock','other.psd','ship.psd',fail=True)
        assert 'other.psd' not in a('locks')
        (alice/'ship.psd').write_bytes(psd())
        (alice/'game.txt').write_text('a\nb\nc\n')
        if len(sys.argv)>1:
            import shutil
            src=Path(sys.argv[1]).resolve()
            shutil.copytree(src,alice,dirs_exist_ok=True,ignore=shutil.ignore_patterns('.vcs','.godot'))
            a('track','.')
        cid=a('describe','<script>alert(1)</script>')
        a('new','Tune flight')
        (alice/'game.txt').write_text('a\nb\nc!\n')
        top=a('snapshot')
        a('prev')
        (alice/'game.txt').write_text('A\nb\nc\n')
        a('snapshot')
        a('next')
        assert (alice/'game.txt').read_text()=='A\nb\nc!\n'
        a('submit')
        a('land',fail=True)
        b('comment',cid,'<img src=x onerror=alert(1)>')
        b('review',cid)
        html=(bob/'.vcs/review.html').read_text()
        assert '<script>' not in html and '<img' not in html
        import ssl, urllib.request
        ticket=b('web-login')
        ctx=ssl.create_default_context(cafile=str(hub/'cert.pem'))
        with urllib.request.urlopen(ticket,context=ctx) as page:
            assert 'sandbox' in page.headers['Content-Security-Policy']
            markup=page.read()
            assert b'<script>' not in markup and b'<img' not in markup
        try:
            urllib.request.urlopen(ticket,context=ctx)
            raise AssertionError('reusable ticket')
        except urllib.error.HTTPError as err:
            assert err.code == 401
        if len(sys.argv)==1:
            b('review','--stack',top)
            b('approve','--stack',top,'--all')
            a('prev')
            (alice/'credits.txt').write_text('Team')
            a('snapshot')
            a('next')
            a('submit','--stack')
            b('approve','--stack',top,'--layers','2',fail=True)
            a('land',fail=True)
            stack=json.loads(b('review','--stack',top,'--json'))
            assert 'credits.txt' in stack['since_review'] and 'game.txt' not in stack['since_review']
            assert stack['since_review'].strip() in b('review','--stack',top,'--since-last')
            page=(bob/'.vcs/stack-review.html').read_text()
            assert 'Since my previous review' in page and '<script>' not in page
            # Another identity using the same checkout must start fresh and
            # must not replace Bob's comparison point or approval receipt.
            other=json.loads(run(VCS,'review','--stack',top,'--json',cwd=bob))
            assert not other['since_review'] and other['digest']!=stack['digest']
            assert json.loads(b('review','--stack',top,'--json'))['since_review']==stack['since_review']
            assert [layer['approved'] for layer in stack['layers']]==[False,True]
            assert [layer['carried'] for layer in stack['layers']]==[False,True]
            assert 'Approved · unchanged patch' in (bob/'.vcs/stack-review.html').read_text()
            b('approve','--stack',top,'--layers','1')
            # Change a reviewed patch and then restore its exact commit ID.
            a('prev')
            for content in ['Another name','Team']:
                (alice/'credits.txt').write_text(content)
                a('snapshot')
                a('next')
                a('submit','--stack')
                a('prev')
            a('next')
            b('approve','--stack',top,'--all',fail=True)
            a('land',fail=True)
            again=json.loads(b('review','--stack',top,'--json'))
            assert [layer['approved'] for layer in again['layers']]==[False,True]
            assert [layer['revision'] for layer in again['layers']]==[layer['revision'] for layer in stack['layers']]
            assert [layer['carried'] for layer in again['layers']]==[False,True]
            assert again['digest']!=stack['digest']
            assert 'No layer patch' in again['since_review']
            b('approve','--stack',top,'--layers','1')
            b('revoke',top)
            a('land',fail=True)
            print('rebased stack retained only the unchanged patch approval')
        b('approve',cid)
        b('review',top)
        b('approve',top)
        b('revoke',top)
        a('land',fail=True)
        b('approve',top)
        a('land','1')
        if len(sys.argv)==1:
            delta=b('review','--stack',top,'--since-last')
            assert 'No longer in stack' in delta and 'credits.txt' in delta
        a('land')
        a('label','build-1')
        if len(sys.argv)==1:
            b('fetch-file','build-1','game.txt',root/'historical')
            assert (root/'historical').read_text()=='A\nb\nc!\n'
            assert json.loads(a('locks','--inspect','ship.psd'))=={'exclusive':True,'owner':'admin'}
            (alice/'share.bin').write_bytes(b'shared asset')
            a('stage','art','share.bin')
            a('shelve','art')
            a('share','art')
            assert 'admin/art' in b('shelves')
            b('receive','admin/art','received')
            b('unshelve','received')
            assert (bob/'share.bin').read_bytes()==b'shared asset'
            (bob/'share.bin').unlink()
            a('stream','create','release')
            assert 'release' in b('stream')
            a('stream','switch','release')
            a('undo',fail=True)
            (alice/'game.txt').rename(alice/'move.txt')
            change=a('describe','Rename')
            a('submit','--all')
            b('review',change)
            b('comment',change,'--line','move.txt','2','check this')
            (alice/'move.txt').write_text('intro\nA\nb\nc!\n')
            a('submit','--all')
            b('review',change)
            assert 'move.txt:3' in (bob/'.vcs/review.html').read_text()
            (alice/'move.txt').write_text('A\nb\nc!\n')
            a('submit','--all')
            b('review',change)
            b('approve',change)
            a('land')
            assert 'game.txt -> move.txt' in a('history','move.txt')
            a('stream','switch','main')
            assert (alice/'game.txt').exists() and not (alice/'move.txt').exists()
        a('label','build-1',fail=True)
        assert 'build-1' in b('labels')
        assert len(b('history','game.txt').splitlines())==2
        a('unlock','ship.psd')
        pin=a('pin').split()[0]
        a('evict',pin,fail=True)
        a('admin','backup')
        a('admin','gc')
        a('sparse','add','game.txt')
        assert not (alice/'ship.psd').exists()
        a('evict',pin)
        assert not list((alice/'.vcs/xorbs').glob('*.xorb'))
        a('offline','prepare','--stack')
        a('sparse','remove','game.txt')
        a('unpin',pin)
        clone=root/'clone'
        clone.mkdir()
        run(VCS,'clone',url,cwd=clone,user='bob')
        for f in alice.rglob('*'):
            if f.is_file() and '.vcs' not in f.parts:
                assert sha(f)==sha(clone/f.relative_to(alice)),f
        print('clone hashes verified',flush=True)
        sparse=root/'sparse'
        sparse.mkdir()
        run(VCS,'clone',url,'--sparse','game.txt',cwd=sparse,user='bob')
        assert (sparse/'game.txt').exists() and not (sparse/'ship.psd').exists()
        assert not list((sparse/'.vcs/xorbs').glob('*.xorb'))
        run(VCS,'sparse','add','ship.psd',cwd=sparse,user='bob')
        assert sha(sparse/'ship.psd')==sha(alice/'ship.psd')
        run(VCS,'offline','prepare','--stack',cwd=clone)
        run(VCS,'fsck','--rebuild-index',cwd=clone)
        # This prefix deduplicates to an existing frame in a much larger pack.
        prefix=first_chunk(psd())
        (alice/'prefix.bin').write_bytes(prefix)
        extra=a('describe','Extract prefix')
        assert 'uploaded 0 pack bytes' in a('submit','--all')
        b('review',extra,'../preview')
        assert (root/'preview/prefix.bin').read_bytes()==prefix
        assert sum(p.stat().st_size for p in (bob/'.vcs/xorbs').glob('*.xorb'))<len(psd())//2
        print('sparse frame reconstruction verified')
        b('approve',extra)
        b('review','--stack',extra)
        (alice/'revision.txt').write_text('revision two')
        a('submit','--all')
        b('approve',extra,fail=True)
        b('approve','--stack',extra,'--all',fail=True)
        b('review',extra)
        b('approve',extra)
        a('land')
        (alice/'private.txt').write_text('private')
        (alice/'public.txt').write_text('selected')
        a('stage','publish','public.txt')
        a('submit','--only','publish','extra',fail=True)
        (alice/'public.txt').write_text('later')
        version=a('staged','publish','--version').splitlines()[0]
        a('submit','--only','publish','--expect','stale',fail=True)
        selected=a('submit','--only','publish','--expect',version).splitlines()[0]
        b('review',selected,'../selection')
        assert (root/'selection/public.txt').read_text()=='selected'
        assert not (root/'selection/private.txt').exists()
        b('approve',selected)
        a('land')
        assert (alice/'public.txt').read_text()=='later'
        assert (alice/'private.txt').read_text()=='private'
        run(VCS,'pull',cwd=clone,user='bob')
        assert (clone/'public.txt').read_text()=='selected'
        assert (clone/'prefix.bin').read_bytes()==prefix
        assert not (clone/'private.txt').exists()
        b('fetch-revision','build-1')
        b('gc')
        b('restore','game.txt','--from','build-1')
        assert (bob/'game.txt').read_text()=='A\nb\nc!\n'
        a('submit',fail=True)
        (alice/'.stackpolicy').write_text('require ci\n')
        a('stage','check','.stackpolicy')
        check=a('submit','--only','check').splitlines()[0]
        b('review',check)
        b('comment',check,'--line','.stackpolicy','1','CI is enabled')
        b('approve',check)
        a('land',fail=True)
        def ci(*args,**kw):return run(VCS,'ci',*args,cwd=bob,user='ci',**kw)
        version=ci('checkout',check,root/'ci-tree')
        assert (root/'ci-tree/.stackpolicy').read_text()=='require ci\n'
        b('ci','report',check,version,'pass',fail=True)
        ci('report',check,'obsolete','pass',fail=True)
        ci('report',check,version,'fail')
        a('land',fail=True)
        ci('report',check,version,'pass')
        a('land')
    finally:
        server.terminate()
        server.wait(timeout=30)
    run(HUB,'checkpoint',hub)
    run(HUB,'doctor',hub)
    run(HUB,'restore',root/'restore',next((hub/'backups').iterdir()))
    run(HUB,'doctor',root/'restore')
