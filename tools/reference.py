"""Independent v1 oracle. Run from workspace root with Python blake3 installed."""
import json
import struct
from pathlib import Path
from blake3 import blake3

gear = struct.unpack("<256Q", blake3(b"studio-vcs-v1-fastcdc-gear-table").digest(2048))
Path("crates/vcs-chunk/src/gear.rs").write_text(
    "pub const GEAR_TABLE: [u64; 256] = [\n" +
    "".join(f"    0x{x:016x},\n" for x in gear) + "];\n")

def cuts(data):
    base = 0
    while base < len(data):
        state = 0
        stop = min(len(data), base + 1048576)
        for i in range(base + 16384, stop):
            state = (2 * state + gear[data[i]]) % (1 << 64)
            mask = 0x3590703530000 if i-base < 65536 else 0xd90003530000
            if not state & mask:
                stop = i
                break
        yield stop
        base = stop

key = blake3(b"studio-vcs-v1", derive_key_context="vcs.v1.chunk").digest()
cases = []
for size in (0, 512, 40960, 1048576, 50 << 20, 200 << 20):
    data = bytes(size) if size == 50 << 20 else blake3(b"v1-test-data").digest(size)
    ends = list(cuts(data))
    hashes = blake3()
    for a, b in zip([0] + ends, ends):
        hashes.update(blake3(data[a:b], key=key).digest())
    cases.append(dict(size=size, ends=ends, digest=hashes.hexdigest()))
    print(size, len(ends), flush=True)
Path("vectors/v1.json").write_text(json.dumps(dict(gear=gear, cases=cases), indent=2)+"\n")
