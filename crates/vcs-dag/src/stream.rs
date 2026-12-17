use super::*;
use std::io::{Read, Write};

const WINDOW: usize = 8 << 20;

impl Blob {
    /// Carry the unfinished chunk across reads so buffer size never affects identity.
    pub fn stream(s: Option<&Store>, mut input: impl Read) -> Result<Self> {
        let mut digest = vcs_core::hasher("vcs.file");
        let mut chunks = Vec::new();
        let mut buf = Vec::new();
        loop {
            let offset = buf.len();
            let n = input.by_ref().take(WINDOW as u64).read_to_end(&mut buf)?;
            digest.update(&buf[offset..]);
            if n < WINDOW
                && buf.len() <= 512
                && chunks.is_empty()
                && digest.count() == buf.len() as u64
            {
                return Self::from_bytes(s, &buf);
            }
            if s.is_none() {
                buf.clear();
                if n < WINDOW {
                    break;
                }
                continue;
            }
            let cut = if n == WINDOW {
                let ends = vcs_chunk::sequential(&buf);
                ends[ends.len() - 2]
            } else {
                buf.len()
            };
            if let Some(store) = s {
                chunks.extend(store.ingest(&buf[..cut])?);
            }
            if n < WINDOW {
                break;
            }
            buf.drain(..cut);
        }
        let manifest = if chunks.len() > 1 {
            prolly(&chunks)?
        } else {
            String::new()
        };
        Ok(Self {
            executable: false,
            id: digest.finalize().to_hex().to_string(),
            inline: vec![],
            chunks,
            manifest,
        })
    }

    pub fn write_to(&self, s: &Store, mut dest: impl Write) -> Result<()> {
        ensure!(self.inline.len() <= 512 && (self.chunks.is_empty() || self.inline.is_empty()));
        ensure!(
            self.manifest
                == if self.chunks.len() > 1 {
                    prolly(&self.chunks)?
                } else {
                    String::new()
                },
            "manifest mismatch"
        );
        let mut digest = vcs_core::hasher("vcs.file");
        dest.write_all(&self.inline)?;
        digest.update(&self.inline);
        let mut remaining = self.chunks.as_slice();
        while !remaining.is_empty() {
            let mut n = 0;
            let mut bytes = 0;
            while n < remaining.len() && bytes < WINDOW as u64 {
                ensure!((1..=1048576).contains(&remaining[n].1));
                bytes += remaining[n].1;
                n += 1;
            }
            let batch = s.read(&remaining[..n])?;
            dest.write_all(&batch)?;
            digest.update(&batch);
            remaining = &remaining[n..];
        }
        ensure!(
            digest.finalize().to_hex().as_str() == self.id,
            "file digest mismatch"
        );
        Ok(())
    }
}

#[test]
fn boundaries() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let s = Store::open(dir.path())?;
    let data: Vec<_> = (0..2 * WINDOW + 21)
        .map(|n| (n.wrapping_mul(1234567) >> 15) as u8)
        .collect();
    for n in [0, 512, 513, WINDOW - 1, WINDOW, WINDOW + 1, data.len()] {
        let original = &data[..n];
        let b = Blob::stream(Some(&s), original)?;
        assert_eq!(b, Blob::preview(original)?);
        let mut out = vec![];
        b.write_to(&s, &mut out)?;
        assert_eq!(out, original);
    }
    Ok(())
}
