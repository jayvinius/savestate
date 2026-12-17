#![forbid(unsafe_code)]
pub mod records;
pub mod xorb;
use std::io::{Error, ErrorKind, Result};
fn check(condition: bool, msg: &'static str) -> Result<()> {
    if !condition {
        return Err(Error::new(ErrorKind::InvalidData, msg));
    }
    Ok(())
}
fn take<'a>(src: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (a, b) = src
        .split_at_checked(n)
        .ok_or(Error::new(ErrorKind::UnexpectedEof, "short record"))?;
    *src = b;
    Ok(a)
}
fn array<const N: usize>(src: &mut &[u8]) -> Result<[u8; N]> {
    Ok(take(src, N)?.try_into().unwrap())
}
fn size(src: &mut &[u8]) -> Result<usize> {
    Ok(u32::from_le_bytes(array(src)?) as usize)
}
