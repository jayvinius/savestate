//! Immutable v1 containers. Open verifies structure and container identity.
//! Read verifies the requested chunk before returning its bytes.
use super::*;
use std::collections::BTreeMap;
use vcs_chunk::{MAX_CHUNK, worth_compressing};
use vcs_core::{Hash32, domain, hash_domain};

const LIMIT: usize = 128 << 20;
const NONE: u16 = u16::MAX;
const ENTRY: usize = 48;

pub fn filename(id: Hash32) -> Result<String> {
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(|e| Error::other(e.to_string()))?;
    Ok(format!("{id}.{:032x}.xorb", u128::from_be_bytes(nonce)))
}

pub struct Writer<'a> {
    bytes: Vec<u8>,
    dicts: &'a [&'a [u8]],
    footer: BTreeMap<Hash32, [u8; 16]>,
}
impl<'a> Writer<'a> {
    pub fn new(old: bool, dicts: &'a [&'a [u8]]) -> Result<Self> {
        check(dicts.len() <= NONE as usize, "too many dictionaries")?;
        let mut bytes = b"VXRB\x01\x00".to_vec();
        bytes.extend([old as u8, 0]);
        bytes.extend((dicts.len() as u16).to_le_bytes());
        for d in dicts {
            check((1..=MAX_CHUNK).contains(&d.len()), "dictionary size")?;
            bytes.extend(hash_domain(domain::DICT, d).0);
        }
        Ok(Self {
            bytes,
            dicts,
            footer: BTreeMap::new(),
        })
    }
    pub fn add(&mut self, raw: &[u8], dict: Option<u16>) -> Result<Hash32> {
        check((1..=MAX_CHUNK).contains(&raw.len()), "chunk size")?;
        let id = hash_domain(domain::CHUNK, raw);
        if self.footer.contains_key(&id) {
            return Ok(id);
        }
        let packed;
        let (codec, idx, payload) = if worth_compressing(raw)? {
            let (c, i) = if let Some(i) = dict {
                let d = self
                    .dicts
                    .get(i as usize)
                    .ok_or(Error::other("dictionary index"))?;
                packed = zstd::bulk::Compressor::with_dictionary(3, d)?.compress(raw)?;
                (2, i)
            } else {
                packed = zstd::bulk::compress(raw, 3)?;
                (1, NONE)
            };
            (c, i, packed.as_slice())
        } else {
            (0, NONE, raw)
        };
        let off = self.bytes.len();
        check(
            off + 44 + payload.len() + ENTRY * (self.footer.len() + 1) + 44 <= LIMIT,
            "Xorb full",
        )?;
        let mut entry = [0; 16];
        entry[..4].copy_from_slice(&(off as u32).to_le_bytes());
        entry[4..8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        entry[8..12].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        entry[12] = codec;
        entry[13..15].copy_from_slice(&idx.to_le_bytes());
        self.footer.insert(id, entry);
        self.bytes.extend(id.0);
        self.bytes.extend(&entry[12..]);
        self.bytes.extend(&entry[8..12]);
        self.bytes.extend(&entry[4..8]);
        self.bytes.extend(payload);
        Ok(id)
    }
    pub fn finish(self) -> (Hash32, Vec<u8>) {
        let mut out = self.bytes;
        let start = out.len() as u32;
        let len = (ENTRY * self.footer.len()) as u32;
        for (id, e) in self.footer {
            out.extend(id.0);
            out.extend(e)
        }
        out.extend(start.to_le_bytes());
        out.extend(len.to_le_bytes());
        let id = hash_domain(domain::XORB, &out);
        out.extend(id.0);
        out.extend(b"BRXV");
        (id, out)
    }
}

pub struct Reader<'a> {
    bytes: &'a [u8],
    footer: &'a [u8],
    dicts: &'a [u8],
    pub old: bool,
    pub id: Hash32,
}
impl<'a> Reader<'a> {
    pub fn open(bytes: &'a [u8]) -> Result<Self> {
        let n = bytes.len();
        check((54..=LIMIT).contains(&n), "container size")?;
        let mut trailer = &bytes[n - 44..];
        let off = size(&mut trailer)?;
        let len = size(&mut trailer)?;
        let id = Hash32(array(&mut trailer)?);
        check(
            trailer == b"BRXV" && off <= n - 44 && len == n - 44 - off && len % ENTRY == 0,
            "trailer",
        )?;
        check(
            hash_domain(domain::XORB, &bytes[..n - 36]) == id,
            "container digest",
        )?;
        let mut frames = &bytes[..off];
        check(take(&mut frames, 6)? == b"VXRB\x01\x00", "header")?;
        let [tier, flags] = array(&mut frames)?;
        check(tier <= 1 && flags == 0, "tier or flags")?;
        let count = u16::from_le_bytes(array(&mut frames)?) as usize;
        let dicts = take(&mut frames, count * 32)?;
        let footer = &bytes[off..n - 44];
        let reader = Self {
            bytes,
            footer,
            dicts,
            old: tier == 1,
            id,
        };
        let mut last = None;
        for e in footer.chunks_exact(ENTRY) {
            check(
                last.is_none_or(|k: &[u8]| k < &e[..32]),
                "unsorted or duplicate footer",
            )?;
            last = Some(&e[..32]);
        }
        // Account for every byte in physical order. Match the complete frame
        // header against the sorted index to rule out gaps and overlapping frames.
        for _ in 0..len / ENTRY {
            let offset = off - frames.len();
            let h = take(&mut frames, 44)?;
            let e = reader.find(&h[..32])?;
            check(
                e[..4] == (offset as u32).to_le_bytes()
                    && e[12..] == h[32..36]
                    && e[8..12] == h[36..40]
                    && e[4..8] == h[40..44],
                "footer mismatch",
            )?;
            let idx = u16::from_le_bytes([h[33], h[34]]);
            let raw = size(&mut &h[36..])?;
            let comp = size(&mut &h[40..])?;
            check(
                h[35] == 0
                    && (1..=MAX_CHUNK).contains(&raw)
                    && comp > 0
                    && comp <= zstd::zstd_safe::compress_bound(MAX_CHUNK),
                "frame limits",
            )?;
            check(
                match h[32] {
                    0 => idx == NONE && raw == comp,
                    1 => idx == NONE,
                    2 => (idx as usize) < count,
                    _ => false,
                },
                "codec or dictionary",
            )?;
            take(&mut frames, comp)?;
        }
        check(frames.is_empty(), "extra frame bytes")?;
        Ok(reader)
    }
    fn find(&self, key: &[u8]) -> Result<&[u8]> {
        let mut entries = self.footer;
        while !entries.is_empty() {
            let mid = entries.len() / ENTRY / 2 * ENTRY;
            let e = &entries[mid..mid + ENTRY];
            match e[..32].cmp(key) {
                std::cmp::Ordering::Equal => return Ok(&e[32..]),
                std::cmp::Ordering::Less => entries = &entries[mid + ENTRY..],
                std::cmp::Ordering::Greater => entries = &entries[..mid],
            }
        }
        Err(Error::new(ErrorKind::NotFound, "missing chunk"))
    }
    pub fn frame_range(&self, id: Hash32) -> Result<std::ops::Range<usize>> {
        let mut e = self.find(&id.0)?;
        let start = size(&mut e)?;
        let len = size(&mut e)?;
        Ok(start..start + 44 + len)
    }
    pub fn ids(&self) -> impl Iterator<Item = Hash32> + '_ {
        self.footer
            .chunks_exact(ENTRY)
            .map(|e| Hash32(e[..32].try_into().unwrap()))
    }
    pub fn dictionaries(&self) -> impl Iterator<Item = Hash32> + '_ {
        self.dicts
            .chunks_exact(32)
            .map(|d| Hash32(d.try_into().unwrap()))
    }
    pub fn read(&self, id: Hash32, dict: Option<&[u8]>) -> Result<Vec<u8>> {
        let mut e = self.find(&id.0)?;
        let start = size(&mut e)? + 44;
        let comp = size(&mut e)?;
        let raw = size(&mut e)?;
        let data = &self.bytes[start..start + comp];
        let out = if e[0] == 0 {
            data.to_vec()
        } else {
            let d = if e[0] == 2 {
                let d = dict.ok_or(Error::other("dictionary required"))?;
                let at = u16::from_le_bytes([e[1], e[2]]) as usize * 32;
                check(
                    (1..=MAX_CHUNK).contains(&d.len())
                        && hash_domain(domain::DICT, d).0 == self.dicts[at..at + 32],
                    "dictionary mismatch",
                )?;
                d
            } else {
                &[]
            };
            check(
                data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
                    && zstd::zstd_safe::find_frame_compressed_size(data) == Ok(comp),
                "expected one Zstd frame",
            )?;
            let mut decoder = zstd::stream::read::Decoder::with_dictionary(data, d)?;
            decoder.window_log_max(20)?;
            use std::io::Read;
            let mut out = Vec::with_capacity(raw);
            decoder.take(raw as u64 + 1).read_to_end(&mut out)?;
            out
        };
        check(
            out.len() == raw && hash_domain(domain::CHUNK, &out) == id,
            "chunk integrity",
        )?;
        Ok(out)
    }
}

/// Reindex contiguous, dictionary-free frames from a range response. Verify
/// all headers, boundaries and raw chunk hashes before admitting the new pack.
pub fn from_frames(mut frames: &[u8], ids: &[Hash32]) -> Result<Vec<u8>> {
    check(!ids.is_empty() && frames.len() <= LIMIT, "invalid range")?;
    let mut out = b"VXRB\x01\0\0\0\0\0".to_vec();
    let mut footer = BTreeMap::new();
    for id in ids {
        let h = take(&mut frames, 44)?;
        check(
            h[..32] == id.0 && h[32] <= 1 && h[33..36] == [255, 255, 0],
            "unexpected frame",
        )?;
        let n = size(&mut &h[40..])?;
        let payload = take(&mut frames, n)?;
        let mut e = (out.len() as u32).to_le_bytes().to_vec();
        e.extend(&h[40..44]);
        e.extend(&h[36..40]);
        e.extend(&h[32..36]);
        check(footer.insert(id.0, e).is_none(), "duplicate range frame")?;
        out.extend(h);
        out.extend(payload);
    }
    check(frames.is_empty(), "unclaimed bytes")?;
    let off = out.len() as u32;
    let len = footer.len() * ENTRY;
    for (id, e) in footer {
        out.extend(id);
        out.extend(e)
    }
    out.extend(off.to_le_bytes());
    out.extend((len as u32).to_le_bytes());
    out.extend(hash_domain(domain::XORB, &out).0);
    out.extend(b"BRXV");
    let reader = Reader::open(&out)?;
    for id in ids {
        reader.read(*id, None)?;
    }
    Ok(out)
}
