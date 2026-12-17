"""Local Git first-parent import and saved stack export. Requires a fresh destination."""
import argparse, hashlib, json, os, re, shutil, subprocess, tempfile
from pathlib import Path

VCS = Path(__file__).resolve().parents[1]/'target/release/vcs'
ENV = {k:v for k,v in os.environ.items() if not k.startswith('GIT_')}
ENV['GIT_TERMINAL_PROMPT']='0'

def git(repo,*args,**kwargs):
    return subprocess.run(['git','-C',repo,*args],check=True,env=ENV,
                          stdout=kwargs.pop('stdout',subprocess.PIPE),**kwargs).stdout

def vcs(repo,*args):
    return subprocess.check_output([VCS,'-C',repo,*args],text=True)

def hydrate(src,path):
    if path.stat().st_size>1024:
        return
    data=path.read_bytes()
    if not data.startswith(b'version https://git-lfs.github.com/spec/v1\n'):
        return
    match=re.fullmatch(rb'version https://git-lfs.github.com/spec/v1\noid sha256:([a-f0-9]{64})\nsize ([0-9]+)\n?',data)
    if not match:
        raise ValueError('Unsupported LFS pointer')
    oid=match[1].decode()
    common=Path(os.fsdecode(git(src,'rev-parse','--path-format=absolute','--git-common-dir').strip()))
    obj=common/'lfs/objects'/oid[:2]/oid[2:4]/oid
    digest=hashlib.sha256()
    with obj.open('rb') as stream, path.open('wb') as out:
        for block in iter(lambda:stream.read(1<<20),b''):
            digest.update(block)
            out.write(block)
    if path.stat().st_size!=int(match[2]) or digest.hexdigest()!=oid:
        raise ValueError('Invalid local LFS object '+oid)

def import_git(src,dest):
    commits=git(src,'rev-list','--first-parent','--reverse','HEAD').decode().splitlines()
    dest.mkdir()
    vcs(dest,'init')
    paths=[]
    for i,oid in enumerate(commits):
        msg=git(src,'show','-s','--format=%B',oid).decode().rstrip()
        if i:
            vcs(dest,'new',msg)
            for name in paths:
                path=dest/name
                path.unlink()
                parent=path.parent
                while parent!=dest and not any(parent.iterdir()):
                    parent.rmdir()
                    parent=parent.parent
        entries=git(src,'ls-tree','-rz',oid).split(b'\0')
        paths=[]
        for entry in filter(None,entries):
            meta,raw=entry.split(b'\t',1)
            mode,kind,blob=meta.decode().split()
            name=raw.decode()
            parts=name.split('/')
            reserved={'','.','..','.git','.godot','.vcs','.vcs-sync-sentinel'}
            if (mode not in ('100644','100755') or kind!='blob' or '\\' in name
                    or ':' in name or any(p.casefold() in reserved or p.endswith((' ','.')) for p in parts)):
                raise ValueError('Unsupported Git entry '+name)
            path=dest/name
            path.parent.mkdir(parents=True,exist_ok=True)
            with path.open('xb') as out:
                git(src,'cat-file','blob',blob,stdout=out)
            hydrate(src,path)
            if mode=='100755':
                path.chmod(0o755)
            paths.append(name)
        for offset in range(0,len(paths),64):
            vcs(dest,'track',*paths[offset:offset+64])
        vcs(dest,'describe',msg)
        vcs(dest,'tag','git-'+oid)
    vcs(dest,'fsck')

def export_git(src,dest):
    layers=json.loads(vcs(src,'layers'))
    dest.mkdir()
    git(dest,'init','--bare','--initial-branch=main')
    with tempfile.TemporaryDirectory() as tmp:
        root=Path(tmp)
        with subprocess.Popen(['git','-C',dest,'fast-import','--quiet','--done'],stdin=subprocess.PIPE,env=ENV) as proc:
            with proc.stdin as out:
                for layer in layers:
                    if not layer['change']:
                        continue
                    tree=root/'files'
                    vcs(src,'export',layer['revision'],tree)
                    msg=layer['message'].encode()
                    when=max(1,layer['created_ms']//1000)
                    out.write(f'commit refs/heads/main\ncommitter Stacksave <export@localhost> {when} +0000\ndata {len(msg)}\n'.encode())
                    out.write(msg+b'\ndeleteall\n')
                    for path in sorted(tree.rglob('*')):
                        if not path.is_file():
                            continue
                        mode='100755' if os.name=='posix' and path.stat().st_mode&0o111 else '100644'
                        out.write(f'M {mode} inline {path.relative_to(tree).as_posix()}\ndata {path.stat().st_size}\n'.encode())
                        with path.open('rb') as source:
                            shutil.copyfileobj(source,out)
                        out.write(b'\n')
                    out.write(b'\n')
                    shutil.rmtree(tree)
                out.write(b'done\n')
            if proc.wait():
                raise RuntimeError('Git import failed')
    git(dest,'fsck','--full')

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('operation',choices=['import','export'])
    parser.add_argument('source',type=Path)
    parser.add_argument('destination',type=Path)
    args=parser.parse_args()
    fn=import_git if args.operation=='import' else export_git
    fn(args.source.resolve(),args.destination.absolute())
