"""Build a playable Godot 4 fixture with native source media. Requires numpy and Pillow."""
import argparse
import shutil
import wave
from pathlib import Path
import numpy as np
from PIL import Image

parser = argparse.ArgumentParser()
parser.add_argument("destination", type=Path)
parser.add_argument("--tiles", type=int, default=4, help="number of unique 8192 square RGBA terrain source maps")
args = parser.parse_args()
root = args.destination
shutil.copytree(Path(__file__).resolve().parents[1] / "fixtures/beacon", root)
for folder in ("art", "sound", "masters"):
    (root / folder).mkdir()
(root / "masters/.gdignore").touch()
rng = np.random.default_rng(39)

def field(w, h, scale):
    a = rng.integers(0, 256, (h // scale, w // scale), dtype=np.uint8)
    return np.asarray(Image.fromarray(a).resize((w,h), Image.Resampling.BICUBIC),dtype=np.float32)/255

w,h = 4096,2304
sky = field(w,h,256)*field(w,h,64) + field(w,h,16)*0.12
rgb = np.stack([12+sky*80,18+sky*62,38+sky*125],axis=2).astype('uint8')
rgb[rng.integers(h,size=13000),rng.integers(w,size=13000)] = [199,230,250]
Image.fromarray(rgb).save(root/'art/nebula.png')
with wave.open(str(root/'sound/tide.wav'),'wb') as f:
    f.setparams((2,2,48000,0,'NONE',''))
    for sec in range(60):
        t = np.arange(48000)/48000+sec
        a = sum(np.sin(2*np.pi*t*hz)*np.sin(np.pi*t/60)**2 for hz in (110,165,220,329.63))
        f.writeframes(np.stack([a,a*0.9+0.15*np.sin(t*692)],axis=1).__mul__(3500).astype('<i2').tobytes())
for i in range(args.tiles):
    # TIFF keeps pixel edits local. Red/green encode terrain gradients, blue
    # stores altitude and alpha is a roughness mask for an artist to paint.
    height = sum(field(8192,8192,k)*weight for k,weight in [(512,.45),(128,.3),(32,.2),(8,.05)])
    pixels=np.empty((8192,8192,4),dtype=np.uint8)
    for j in (0,1):
        pixels[:,:,j]=np.clip(128+np.gradient(height,axis=j)*6000,0,255)
    pixels[:,:,2]=height*255
    pixels[:,:,3]=rng.integers(64,240,(8192,8192),dtype=np.uint8)
    Image.fromarray(pixels).save(root/f'masters/terrain-{i:04}.tiff',compression='raw')
    print(i+1, 'terrain masters written',flush=True)
