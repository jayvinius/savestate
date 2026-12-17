"""Generate byte-for-byte format fixtures independently of Rust."""
import struct
from pathlib import Path

import cbor2
from blake3 import blake3


def digest(domain, data):
    key = blake3(b"studio-vcs-v1", derive_key_context="vcs.v1." + domain).digest()
    return blake3(data, key=key).digest()


def seal(data):
    crc = 0xffffffff
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = (crc >> 1) ^ (0x82f63b78 if crc & 1 else 0)
    return data + struct.pack("<I", crc ^ 0xffffffff)


def write(name, data):
    Path("vectors", name).write_bytes(data)


obj = cbor2.dumps({24: None, 0: -25}, canonical=True)
write("object.cbor", obj)
write("meta.mpack", b"VMPK" + struct.pack("<HH", 1, 0) +
      seal(struct.pack("<BI", 7, len(obj)) + obj))
prev = bytes(32)
log = b""
for seq in [1, 2]:
    frame = seal(b"VCJN" + struct.pack("<Q32sI", seq, prev, len(obj)) + obj)
    prev = digest("journal", prev + frame)
    log += frame
write("control.cjournal", log)
write("commit.witness", seal(b"VCWT" + struct.pack("<QQ32s16s", 3, 2, prev, bytes(range(16)))))

raw = b"abc"
chunk = digest("chunk", raw)
header = b"VXRB" + struct.pack("<HBBH", 1, 0, 0, 0)
frame = chunk + struct.pack("<BHBII", 0, 65535, 0, 3, 3) + raw
footer = chunk + struct.pack("<IIIBHB", len(header), 3, 3, 0, 65535, 0)
body = header + frame + footer + struct.pack("<II", len(header + frame), len(footer))
write("raw.xorb", body + digest("xorb", body) + b"BRXV")

# Identity vectors exercise directory recursion and manifest node grouping.
empty = digest("tree", cbor2.dumps({0: []}, canonical=True))
sig = {0: "", 1: "", 2: 0, 3: 0}
commit = {0: bytes(16), 1: [], 2: [0, empty], 3: sig, 4: sig, 5: "", 6: {}}
write("genesis.cbor", cbor2.dumps(commit, canonical=True))
layer = [[digest("chunk", struct.pack("<I", i)), i+1] for i in range(3000)]
level = 0
while len(layer)>1:
    nodes, block = [], []
    for i, item in enumerate(layer):
        block.append(item)
        if len(block)==1024 or (len(block)>=32 and item[0][0]==0) or i+1==len(layer):
            obj = cbor2.dumps({0:level,1:block},canonical=True)
            nodes.append([digest("manifest",obj),sum(x[1] for x in block)])
            block = []
    layer=nodes
    level+=1
write("prolly.bin",layer[0][0])
