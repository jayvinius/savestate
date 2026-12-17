"""Create the three-change demo stack in a newly generated Beacon Drift checkout."""
from pathlib import Path
import subprocess
import sys
from PIL import Image

game=Path(sys.argv[1]).resolve()
vcs=Path(__file__).resolve().parents[1]/'target/release/vcs'
assert (game/'project.godot').exists() and not (game/'.vcs').exists()
def run(*args):
    subprocess.run([vcs,'-C',game,*args],check=True)

run('init')
run('track','.')
run('describe','Import Beacon Drift, music and terrain sources')
run('new','Paint a sheltered lagoon into the first terrain master')
terrain=game/'masters/terrain-0000.tiff'
with Image.open(terrain) as im:
    im.load()
    im.paste((30,110,190,255),(2048,4096,2560,4608))
    im.save(terrain,compression='raw')
run('snapshot')
run('new','Increase flight speed for shorter routes')
pilot=game/'pilot.gd'
assert 'delta * 310' in pilot.read_text()
pilot.write_text(pilot.read_text().replace('delta * 310','delta * 340'))
run('snapshot')
run('log')
run('fsck')
