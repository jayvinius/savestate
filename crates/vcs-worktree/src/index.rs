//! A rebuildable, workspace-local stat cache. Platforms without reliable
//! change-time information always fall back to content hashing.
use super::*;
type Stamp = [u64; 7];
#[cfg(unix)]
pub fn stamp(m: &fs::Metadata) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    if !m.is_file() || (m.mtime_nsec() == 0 && m.ctime_nsec() == 0) {
        return None;
    }
    Some([
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime() as u64,
        m.mtime_nsec() as u64,
        m.ctime() as u64,
        m.ctime_nsec() as u64,
    ])
}
#[cfg(not(unix))]
pub fn stamp(_: &fs::Metadata) -> Option<Stamp> {
    None
}
pub type Index = BTreeMap<String, (Stamp, String, bool)>;
pub fn load(path: &Path) -> Index {
    let Ok(buf) = fs::read(path) else {
        return Index::new();
    };
    if buf.len() < 32 || vcs_core::hash_domain("stat", &buf[32..]).0 != buf[..32] {
        return Index::new();
    }
    vcs_store::decode(&buf[32..]).unwrap_or_default()
}
pub fn save(path: &Path, entries: &Index) -> Result<()> {
    let data = vcs_store::encode(entries)?;
    let mut buf = vcs_core::hash_domain("stat", &data).0.to_vec();
    buf.extend(data);
    // Cache loss is safe. The digest rejects torn or corrupt writes.
    use std::io::Write;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("index parent")?)?;
    tmp.write_all(&buf)?;
    tmp.persist(path)?;
    Ok(())
}
