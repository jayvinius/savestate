"""Create a playable local Godot dock demo without touching the source checkout."""
from pathlib import Path
import os, shutil, subprocess, sys

repo = Path(__file__).resolve().parents[1]
vcs = repo / 'target/release/vcs'
godot = Path(os.environ.get('GODOT',repo/'target/Godot.app/Contents/MacOS/Godot')).resolve()
src = repo/'generated/BeaconDrift'
dest = Path(sys.argv[1]).resolve() if len(sys.argv)>1 else repo/'generated/AgentDemo'
if not (src/'project.godot').exists() or not godot.is_file():
    sys.exit('Generate BeaconDrift and set GODOT to the editor executable first.')
shutil.copytree(src,dest,ignore=shutil.ignore_patterns('.godot','.vcs','masters'))
shutil.copyfile(repo/'fixtures/beacon/smoke.gd',dest/'smoke.gd')
shutil.copytree(repo/'plugins/godot/addons',dest/'addons')
with (dest/'project.godot').open('a') as cfg:
    cfg.write('\n[editor_plugins]\nenabled=PackedStringArray("res://addons/stacksave/plugin.cfg")\n')
def cli(*args):
    subprocess.run([vcs,'-C',dest,*args],check=True)
def assets(rgb,x):
    (dest/'hull.tres').write_text(f'''[gd_resource type="StandardMaterial3D" format=3]
[resource]
albedo_color = Color({rgb}, 1)
roughness = 0.35
''')
    (dest/'drift.tres').write_text(f'''[gd_resource type="Animation" format=3]
[resource]
length = 2.0
tracks/0/type = "position_3d"
tracks/0/path = NodePath("Ship")
tracks/0/keys = PackedFloat32Array(0, 1, 0, 0, 0, 1, 1, {x}, 0, 0, 2, 1, 0, 0, 0)
''')
cli('init')
assets('0.1, 0.4, 0.9',0.25)
subprocess.run([godot,'--headless','--path',dest,'--import'],check=True,
               env=dict(os.environ, STACKSAVE_BIN=str(vcs)))
cli('describe','Beacon Drift and sample review resources')
cli('tag','playtest')
cli('new','Tune the first route')
pilot=dest/'pilot.gd'
pilot.write_text(pilot.read_text().replace('rng.seed = 2718','rng.seed = 2719'))
cli('snapshot')
assets('0.9, 0.3, 0.05',-0.65)
pilot=dest/'pilot.gd'
pilot.write_text(pilot.read_text().replace('delta * 340','delta * 375').replace(' < 24:', ' < 28:'))
cli('stage','Paint','hull.tres')
cli('stage','Movement','drift.tres')
cli('pending')
