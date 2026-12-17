#![forbid(unsafe_code)]
mod gear;
pub use gear::GEAR_TABLE;
use rayon::prelude::*;
use vcs_core::{Hash32, domain, hash_domain};

pub const CHUNKER_VERSION: u8 = 1;
pub const INLINE_LIMIT: usize = 512;
pub const MIN_CHUNK: usize = 16 << 10;
pub const AVG_CHUNK: usize = 64 << 10;
pub const MAX_CHUNK: usize = 1 << 20;
const WINDOW: usize = 16 << 20;
const MASK_S: u64 = 0x0003_5907_0353_0000;
const MASK_L: u64 = 0x0000_D900_0353_0000;

fn next(data: &[u8], base: usize) -> usize {
    let len = (data.len() - base).min(MAX_CHUNK);
    let mut fp = 0u64;
    for (i, &b) in data[base..base + len].iter().enumerate().skip(MIN_CHUNK) {
        fp = (fp << 1).wrapping_add(GEAR_TABLE[b as usize]);
        let mask = if i < AVG_CHUNK { MASK_S } else { MASK_L };
        if fp & mask == 0 {
            return base + i;
        }
    }
    base + len
}

// Never introduce a synthetic cut at a window boundary.
fn scan(data: &[u8], mut pos: usize, end: usize) -> Vec<usize> {
    let mut cuts = vec![];
    while pos < end {
        pos = next(data, pos);
        if pos <= end {
            cuts.push(pos)
        }
    }
    cuts
}
pub fn sequential(data: &[u8]) -> Vec<usize> {
    scan(data, 0, data.len())
}
pub fn parallel(data: &[u8]) -> Vec<usize> {
    if data.len() <= WINDOW {
        return sequential(data);
    }
    let windows: Vec<_> = (0..data.len().div_ceil(WINDOW))
        .into_par_iter()
        .map(|i| scan(data, i * WINDOW, ((i + 1) * WINDOW).min(data.len())))
        .collect();
    let mut cuts = vec![];
    for (i, local) in windows.into_iter().enumerate() {
        let end = ((i + 1) * WINDOW).min(data.len());
        let mut pos = cuts.last().copied().unwrap_or(0);
        if pos == i * WINDOW {
            cuts.extend(local);
            continue;
        }
        while pos < end {
            pos = next(data, pos);
            if pos > end {
                break;
            }
            cuts.push(pos);
            if let Ok(j) = local.binary_search(&pos) {
                cuts.extend_from_slice(&local[j + 1..]);
                break;
            }
        }
    }
    cuts
}
pub fn chunks(data: &[u8]) -> Vec<(std::ops::Range<usize>, Hash32)> {
    let ends = parallel(data);
    ends.par_iter()
        .enumerate()
        .map(|(i, &end)| {
            let start = if i == 0 { 0 } else { ends[i - 1] };
            (start..end, hash_domain(domain::CHUNK, &data[start..end]))
        })
        .collect()
}
pub fn worth_compressing(data: &[u8]) -> std::io::Result<bool> {
    let probe = &data[..data.len().min(4096)];
    Ok(zstd::bulk::compress(probe, 1)?.len() * 10 < probe.len() * 9)
}
