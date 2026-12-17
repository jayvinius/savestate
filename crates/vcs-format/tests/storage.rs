use proptest::prelude::*;
use vcs_core::{Hash32, domain, hash_domain};
use vcs_format::{records::*, xorb::*};

fn resign(bytes: &mut [u8]) {
    let end = bytes.len() - 36;
    let digest = hash_domain(domain::XORB, &bytes[..end]);
    bytes[end..end + 32].copy_from_slice(&digest.0);
}
fn fixture() -> Vec<u8> {
    let mut w = Writer::new(false, &[]).unwrap();
    w.add(b"abc", None).unwrap();
    w.add(&[42; 8192], None).unwrap();
    w.finish().1
}
#[test]
fn mixed_roundtrip() {
    let d = &[b"example dictionary".as_slice()];
    let mut w = Writer::new(true, d).unwrap();
    let raw = w.add(b"hi", None).unwrap();
    assert_eq!(raw, w.add(b"hi", None).unwrap());
    let z = w.add(&vec![1; 1 << 20], None).unwrap();
    let dict = w.add(&[2; 4096], Some(0)).unwrap();
    assert!(w.add(&vec![1; (1 << 20) + 1], None).is_err());
    let (id, bytes) = w.finish();
    assert_ne!(filename(id).unwrap(), filename(id).unwrap());
    let r = Reader::open(&bytes).unwrap();
    assert!(r.old);
    assert_eq!(r.id, id);
    assert_eq!(r.ids().count(), 3);
    assert_eq!(r.read(raw, None).unwrap(), b"hi");
    assert_eq!(r.read(z, None).unwrap(), vec![1; 1 << 20]);
    assert!(r.read(dict, None).is_err());
    assert!(r.read(dict, Some(b"wrong")).is_err());
    assert_eq!(r.read(dict, Some(d[0])).unwrap(), [2; 4096]);
}

#[test]
fn corruption_and_offsets() {
    let original = fixture();
    let n = original.len();
    for i in 0..n {
        assert!(Reader::open(&original[..i]).is_err());
        let mut b = original.clone();
        b[i] ^= 1;
        assert!(Reader::open(&b).is_err());
    }
    for i in [n - 44, n - 40, n - 44 - 48 + 32, n - 44 - 96 + 32, 10 + 40] {
        let mut b = original.clone();
        b[i..i + 4].fill(255);
        resign(&mut b);
        assert!(Reader::open(&b).is_err());
    }
    let mut b = original;
    b[54] ^= 1;
    resign(&mut b);
    let r = Reader::open(&b).unwrap();
    assert!(r.read(hash_domain(domain::CHUNK, b"abc"), None).is_err());
}

// Build a structurally consistent one-frame container around arbitrary
// compressed bytes. Both copies of each length and the digest must agree.
fn wrapped(payload: &[u8]) -> (Hash32, Vec<u8>) {
    let mut w = Writer::new(false, &[]).unwrap();
    let id = w.add(&[0; 4096], None).unwrap();
    let mut b = w.finish().1;
    let n = b.len();
    b.splice(54..n - 92, payload.iter().copied());
    let off = 54 + payload.len();
    for i in [50, off + 36] {
        b[i..i + 4].copy_from_slice(&(payload.len() as u32).to_le_bytes())
    }
    b[off + 48..off + 52].copy_from_slice(&(off as u32).to_le_bytes());
    resign(&mut b);
    (id, b)
}
#[test]
fn zstd_limits() {
    let valid = zstd::bulk::compress(&[0; 4096], 3).unwrap();
    let (id, b) = wrapped(&valid);
    assert_eq!(Reader::open(&b).unwrap().read(id, None).unwrap(), [0; 4096]);
    let mut huge_window = valid.clone();
    // Replace single-segment header with a 128 MiB window and no content size.
    assert_eq!(valid[4], 0x60);
    huge_window.splice(4..7, [0, 17 << 3]);
    for payload in [
        zstd::bulk::compress(&vec![0; 8 << 20], 1).unwrap(),
        zstd::bulk::compress(&[0; 8192], 1).unwrap(),
        huge_window,
        [valid.clone(), valid].concat(),
    ] {
        let (id, b) = wrapped(&payload);
        assert!(Reader::open(&b).unwrap().read(id, None).is_err());
    }
}

#[test]
fn metadata_crc() {
    let mut bytes = PACK_HEADER.to_vec();
    bytes.extend(metadata(1, &[0xa0]).unwrap());
    bytes.extend(metadata(2, &[0x81, 1]).unwrap());
    assert_eq!(
        unpack(&bytes).unwrap(),
        vec![(1, &[0xa0][..]), (2, &[0x81, 1][..])]
    );
    for i in 0..bytes.len() {
        let mut b = bytes.clone();
        b[i] ^= 1;
        assert!(unpack(&b).is_err())
    }
    assert!(metadata(3, &[0x18, 0]).is_err());
}
#[test]
fn recovery() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let mut chain = Chain::GENESIS;
    let mut log = chain.append(&[0xa0]).unwrap();
    let first = Witness::publish(dir, chain, [1; 16]).unwrap();
    let checkpoint = chain;
    let frame = chain.append(&[0xa1, 0, 1]).unwrap();
    log.extend(&frame);
    let second = Witness::publish(dir, chain, [1; 16]).unwrap();
    assert_eq!(Witness::load(dir).unwrap(), second);
    second.verify_prefix(Chain::GENESIS, &log).unwrap();
    second.verify_prefix(checkpoint, &frame).unwrap();
    first.verify_prefix(Chain::GENESIS, &log).unwrap();
    for n in 0..log.len() {
        assert!(second.verify_prefix(Chain::GENESIS, &log[..n]).is_err());
        let mut b = log.clone();
        b[n] ^= 1;
        assert!(second.verify_prefix(Chain::GENESIS, &b).is_err());
    }
    let mut other = Chain::GENESIS;
    let mut fork = other.append(&[0x80]).unwrap();
    fork.extend(other.append(&[0x81, 0]).unwrap());
    assert!(second.verify_prefix(Chain::GENESIS, &fork).is_err());
    assert!(Witness::publish(dir, checkpoint, [1; 16]).is_err());
    for n in 0..72 {
        std::fs::write(dir.join("commit.witness.b"), &second.encode()[..n]).unwrap();
        assert_eq!(Witness::load(dir).unwrap(), first);
    }
    std::fs::write(dir.join("commit.witness.a"), []).unwrap();
    assert!(Witness::load(dir).is_err());
}
proptest! {
    #[test]
    fn mutate_xorb(edits in prop::collection::vec((any::<usize>(), any::<u8>()), 1..12)) {
        let mut b = fixture();
        let n = b.len() - 36;
        for (i, x) in edits {
            b[i % n] ^= x;
        }
        resign(&mut b);
        if let Ok(reader) = Reader::open(&b) {
            for id in reader.ids() {
                if let Ok(data) = reader.read(id, None) {
                    prop_assert_eq!(hash_domain(domain::CHUNK, &data), id);
                }
            }
        }
    }

    #[test]
    fn fuzz_compressed(tail in prop::collection::vec(any::<u8>(), 1..256), keep_header in any::<bool>()) {
        // Preserve the magic so mutations reach the Zstd frame parser.
        let mut payload = zstd::bulk::compress(&[0;4096], 3).unwrap();
        payload.truncate(if keep_header { 7 } else { 4 });
        payload.extend(tail);
        let (id, b) = wrapped(&payload);
        if let Ok(data) = Reader::open(&b).unwrap().read(id, None) {
            prop_assert_eq!(data, &[0;4096][..]);
        }
    }
}

#[test]
fn edited_asset_reuses_chunks_and_reconstructs() {
    let mut asset = vec![0; 4 << 20];
    let mut state = 42u64;
    for byte in &mut asset {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        *byte = (state >> 56) as u8;
    }
    let mut writer = Writer::new(false, &[]).unwrap();
    let mut original = std::collections::HashSet::new();
    for (range, id) in vcs_chunk::chunks(&asset) {
        assert_eq!(writer.add(&asset[range], None).unwrap(), id);
        original.insert(id);
    }
    asset.splice(200000..200000, *b"local edit");
    let edited = vcs_chunk::chunks(&asset);
    let mut added = 0;
    for (range, id) in &edited {
        if !original.contains(id) {
            added += range.len();
            assert_eq!(writer.add(&asset[range.clone()], None).unwrap(), *id);
        }
    }
    assert!((1..asset.len() / 10).contains(&added));
    let (_, bytes) = writer.finish();
    let reader = Reader::open(&bytes).unwrap();
    for (range, id) in edited {
        assert_eq!(reader.read(id, None).unwrap(), asset[range]);
    }
}

#[test]
fn independent_binary_vectors() {
    let payload = include_bytes!("../../../vectors/object.cbor");
    let mut pack = PACK_HEADER.to_vec();
    pack.extend(metadata(7, payload).unwrap());
    assert_eq!(pack, include_bytes!("../../../vectors/meta.mpack"));
    let mut chain = Chain::GENESIS;
    let mut log = chain.append(payload).unwrap();
    log.extend(chain.append(payload).unwrap());
    assert_eq!(log, include_bytes!("../../../vectors/control.cjournal"));
    let witness = Witness {
        generation: 3,
        head: chain,
        incarnation: std::array::from_fn(|i| i as u8),
    };
    assert_eq!(
        &witness.encode(),
        include_bytes!("../../../vectors/commit.witness")
    );
    let mut w = Writer::new(false, &[]).unwrap();
    w.add(b"abc", None).unwrap();
    assert_eq!(w.finish().1, include_bytes!("../../../vectors/raw.xorb"));
}

#[test]
fn range_repacking() {
    let mut w = Writer::new(false, &[]).unwrap();
    let first = w.add(&[1; 60000], None).unwrap();
    let second = w.add(b"small", None).unwrap();
    w.add(&[3; 4096], None).unwrap();
    let (_, bytes) = w.finish();
    let r = Reader::open(&bytes).unwrap();
    let mut frames =
        bytes[r.frame_range(first).unwrap().start..r.frame_range(second).unwrap().end].to_vec();
    let out = from_frames(&frames, &[first, second]).unwrap();
    assert_eq!(Reader::open(&out).unwrap().ids().count(), 2);
    assert!(from_frames(&frames, &[second, first]).is_err());
    assert!(from_frames(&frames, &[first]).is_err());
    *frames.last_mut().unwrap() ^= 1;
    assert!(from_frames(&frames, &[first, second]).is_err());
}
