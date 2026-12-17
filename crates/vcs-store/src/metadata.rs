//! Side objects are available only during local state IO. Network serialization
//! and canonical IDs always use self-contained values.
use super::*;
use std::cell::RefCell;
thread_local! {static ROOT:RefCell<Option<PathBuf>>=const{RefCell::new(None)};}
pub(super) fn scoped<T>(root: &Path, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<PathBuf>);
    impl Drop for Reset {
        fn drop(&mut self) {
            ROOT.set(self.0.take())
        }
    }
    let _reset = Reset(ROOT.replace(Some(root.join("meta"))));
    f()
}
pub fn active() -> bool {
    ROOT.with_borrow(Option::is_some)
}
fn path(id: &str) -> Result<PathBuf> {
    hash(id)?;
    ROOT.with_borrow(|root| {
        Ok(root
            .as_ref()
            .context("external metadata disabled")?
            .join(format!("{id}.mpack")))
    })
}
pub fn put<T: Serialize>(node: &T) -> Result<String> {
    let payload = vcs_core::encode(Value::Bytes(zstd::bulk::compress(&encode(node)?, 1)?))?;
    let mut bytes = vcs_format::records::PACK_HEADER.to_vec();
    bytes.extend(vcs_format::records::metadata(1, &payload)?);
    let id = digest("vcs.state", &bytes);
    let p = path(&id)?;
    if p.try_exists()? {
        ensure!(fs::read(&p)? == bytes, "corrupt tree node {id}");
    } else {
        atomic(&p, &bytes)?;
    }
    Ok(id)
}
pub fn get<T: DeserializeOwned>(id: &str) -> Result<T> {
    let bytes = fs::read(path(id)?).with_context(|| format!("reading tree node {id}"))?;
    ensure!(digest("vcs.state", &bytes) == id, "corrupt tree node {id}");
    let records = vcs_format::records::unpack(&bytes)?;
    ensure!(records.len() == 1 && records[0].0 == 1);
    let Value::Bytes(z) = decode(records[0].1)? else {
        anyhow::bail!("invalid tree node")
    };
    Ok(ciborium::from_reader(zstd::stream::Decoder::new(
        z.as_slice(),
    )?)?)
}

pub fn directory() -> Option<PathBuf> {
    ROOT.with_borrow(Clone::clone)
}
pub fn load<T: DeserializeOwned>(dir: &Path, id: &str) -> Result<T> {
    scoped(dir.parent().context("invalid metadata directory")?, || {
        get(id)
    })
}
thread_local! {static MARK:RefCell<Option<BTreeSet<String>>>=const{RefCell::new(None)};}
pub fn collecting() -> bool {
    MARK.with_borrow(Option::is_some)
}
pub fn mark(id: &str) -> bool {
    MARK.with_borrow_mut(|m| m.as_mut().is_some_and(|set| set.insert(id.to_owned())))
}
pub(super) fn collect(f: impl FnOnce() -> Result<()>) -> Result<BTreeSet<String>> {
    MARK.set(Some(BTreeSet::new()));
    let result = f();
    let live = MARK.take().unwrap();
    result?;
    Ok(live)
}
