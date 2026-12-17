//! Checksummed record codecs. A Chain is advanced only on a complete frame.
use super::*;
use std::{
    fs::{self, File},
    io::Write,
    path::Path,
};
use vcs_core::{Hash32, domain, hash_domain, validate};

pub const PACK_HEADER: &[u8; 8] = b"VMPK\x01\0\0\0";
pub const SEGMENT_LIMIT: usize = 64 << 20;
fn seal(out: &mut Vec<u8>) {
    out.extend(crc32c::crc32c(out).to_le_bytes())
}
fn verify(start: &[u8], rest: &mut &[u8]) -> Result<()> {
    let n = start.len() - rest.len();
    check(
        crc32c::crc32c(&start[..n]).to_le_bytes() == array::<4>(rest)?,
        "CRC32C mismatch",
    )
}
fn record(mut out: Vec<u8>, payload: &[u8]) -> Result<Vec<u8>> {
    check(payload.len() <= u32::MAX as usize, "record size")?;
    validate(payload)?;
    out.extend((payload.len() as u32).to_le_bytes());
    out.extend(payload);
    seal(&mut out);
    Ok(out)
}
pub fn metadata(kind: u8, payload: &[u8]) -> Result<Vec<u8>> {
    record(vec![kind], payload)
}
pub fn unpack(mut input: &[u8]) -> Result<Vec<(u8, &[u8])>> {
    check(take(&mut input, 8)? == PACK_HEADER, "pack header")?;
    let mut out = vec![];
    while !input.is_empty() {
        let start = input;
        let [kind] = array(&mut input)?;
        let n = size(&mut input)?;
        let payload = take(&mut input, n)?;
        verify(start, &mut input)?;
        validate(payload)?;
        out.push((kind, payload));
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chain {
    pub seq: u64,
    pub hash: Hash32,
}
impl Chain {
    pub const GENESIS: Self = Self {
        seq: 0,
        hash: Hash32([0; 32]),
    };
    fn next(&self) -> Result<u64> {
        self.seq
            .checked_add(1)
            .ok_or(Error::other("sequence exhausted"))
    }
    fn advance(&mut self, frame: &[u8]) {
        let mut preimage = self.hash.0.to_vec();
        preimage.extend(frame);
        self.hash = hash_domain(domain::JOURNAL, &preimage);
        self.seq += 1;
    }
    pub fn append(&mut self, payload: &[u8]) -> Result<Vec<u8>> {
        check(
            payload.len() <= SEGMENT_LIMIT - 52,
            "journal frame too large",
        )?;
        let mut frame = b"VCJN".to_vec();
        frame.extend(self.next()?.to_le_bytes());
        frame.extend(self.hash.0);
        let frame = record(frame, payload)?;
        self.advance(&frame);
        Ok(frame)
    }
    pub fn replay<'a>(&mut self, input: &mut &'a [u8]) -> Result<&'a [u8]> {
        let mut rest = *input;
        check(take(&mut rest, 4)? == b"VCJN", "journal magic")?;
        check(
            u64::from_le_bytes(array(&mut rest)?) == self.next()?,
            "journal sequence",
        )?;
        check(
            array::<32>(&mut rest)? == self.hash.0,
            "broken journal chain",
        )?;
        let n = size(&mut rest)?;
        check(n <= SEGMENT_LIMIT - 52, "journal frame too large")?;
        let payload = take(&mut rest, n)?;
        verify(input, &mut rest)?;
        validate(payload)?;
        self.advance(&input[..input.len() - rest.len()]);
        *input = rest;
        Ok(payload)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Witness {
    pub generation: u64,
    pub head: Chain,
    pub incarnation: [u8; 16],
}
impl Witness {
    pub fn encode(self) -> [u8; 72] {
        let mut out = b"VCWT".to_vec();
        out.extend(self.generation.to_le_bytes());
        out.extend(self.head.seq.to_le_bytes());
        out.extend(self.head.hash.0);
        out.extend(self.incarnation);
        seal(&mut out);
        out.try_into().unwrap()
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut rest = bytes;
        check(
            bytes.len() == 72 && take(&mut rest, 4)? == b"VCWT",
            "witness layout",
        )?;
        let generation = u64::from_le_bytes(array(&mut rest)?);
        let seq = u64::from_le_bytes(array(&mut rest)?);
        let hash = Hash32(array(&mut rest)?);
        let incarnation = array(&mut rest)?;
        verify(bytes, &mut rest)?;
        Ok(Self {
            generation,
            head: Chain { seq, hash },
            incarnation,
        })
    }
    /// Call after the journal has been synced, with one serialized writer.
    pub fn publish(dir: &Path, head: Chain, incarnation: [u8; 16]) -> Result<Self> {
        let generation = match slots(dir)? {
            Some(prev) => {
                check(
                    head.seq > prev.head.seq || head == prev.head,
                    "witness regression",
                )?;
                prev.generation
                    .checked_add(1)
                    .ok_or(Error::other("generation exhausted"))?
            }
            None => 1,
        };
        let w = Self {
            generation,
            head,
            incarnation,
        };
        let path = dir.join(slot(generation));
        #[cfg(unix)]
        let created = !path.try_exists()?;
        let mut file = File::create(path)?;
        file.write_all(&w.encode())?;
        file.sync_all()?;
        #[cfg(unix)]
        if created {
            File::open(dir)?.sync_all()?;
        }
        Ok(w)
    }
    pub fn load(dir: &Path) -> Result<Self> {
        slots(dir)?.ok_or(Error::other("missing witnesses"))
    }
    /// Input starts immediately after the trusted checkpoint. Require the
    /// exact witnessed prefix even when more journal frames follow it.
    pub fn verify_prefix(&self, mut checkpoint: Chain, mut bytes: &[u8]) -> Result<()> {
        while checkpoint.seq < self.head.seq {
            checkpoint.replay(&mut bytes)?;
        }
        check(checkpoint == self.head, "journal disagrees with witness")
    }
}
fn slot(generation: u64) -> &'static str {
    if generation % 2 == 1 {
        "commit.witness.a"
    } else {
        "commit.witness.b"
    }
}
fn slots(dir: &Path) -> Result<Option<Witness>> {
    let mut present = false;
    let mut valid = vec![];
    for name in [slot(1), slot(2)] {
        match fs::read(dir.join(name)) {
            Ok(bytes) => {
                present = true;
                if let Ok(w) = Witness::decode(&bytes) {
                    if slot(w.generation) == name {
                        valid.push(w)
                    }
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    check(!present || !valid.is_empty(), "no valid witness")?;
    Ok(valid.into_iter().max_by_key(|w| w.generation))
}
