"""Warm status latency and fast-save detection with a native watcher."""
import json, tempfile, time, sys, subprocess, statistics
from pathlib import Path
vcs=Path(__file__).resolve().parents[1]/'target/release/vcs'
count=int(sys.argv[1]) if len(sys.argv)>1 else 100000
with tempfile.TemporaryDirectory() as d:
    def call(*args):
        return subprocess.check_output([vcs,*args],cwd=d,text=True)
    call('init')
    for i in range(count):
        p=Path(d)/str(i//1000)/str(i)
        if i%1000==0:p.parent.mkdir()
        p.write_text('source asset %d'%i)
    call('snapshot')
    w=subprocess.Popen([vcs,'agent'],cwd=d,stdout=subprocess.PIPE,text=True)
    try:
        assert w.stdout.readline().strip()=='watch ready'
        times=[]
        for _ in range(15):
            start=time.monotonic()
            assert not call('status')
            times.append(1000*(time.monotonic()-start))
        print(count,'files, median ms',statistics.median(times),'max',max(times),flush=True)
        p.write_text('edited')
        assert json.loads(call('pending'))['unassigned']==[str(p.relative_to(d))]
        assert call('status').startswith('M ')
        p.unlink()
        assert call('status').startswith('D ')
        print('edit and delete visible')
    finally:
        w.terminate()
        w.wait()
