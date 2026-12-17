"""Run signed HTTP/2 pack transfer against a new, temporary loopback hub."""
import os, pathlib, shutil, socket, subprocess, sys, tempfile, time
gib=int(sys.argv[1]) if len(sys.argv)>1 else 1
root=pathlib.Path(__file__).resolve().parents[1]
bin=root/'target/release'
with tempfile.TemporaryDirectory(dir=bin) as d:
    assert 0<gib and shutil.disk_usage(d).free > (gib*1.4+5)*2**30
    hub=pathlib.Path(d)/'hub'
    with socket.socket() as sock:
        sock.bind(('127.0.0.1',0))
        addr=sock.getsockname()
    endpoint='127.0.0.1:'+str(addr[1])
    subprocess.run([bin/'vcs-server','init',hub],check=True)
    p=subprocess.Popen([bin/'vcs-server','serve',hub,endpoint])
    try:
        for _ in range(100):
            try:
                socket.create_connection(addr,timeout=.1).close()
                break
            except OSError:
                time.sleep(.05)
        subprocess.run([bin/'examples/transfer','https://'+endpoint,str(gib)],check=True,
            env=dict(os.environ,STACK_KEY=str(hub/'admin.secret'),STACK_CA=str(hub/'cert.pem'),STACK_USER='admin'))
    finally:
        p.terminate()
        p.wait()
