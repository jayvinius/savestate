#![forbid(unsafe_code)]
pub use ciborium::Value;
use std::io::{Error, Result};
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Hash32(pub [u8; 32]);

pub mod domain {
    pub const CHUNK: &str = "vcs.v1.chunk";
    pub const MANIFEST: &str = "vcs.v1.manifest";
    pub const TREE: &str = "vcs.v1.tree";
    pub const COMMIT: &str = "vcs.v1.commit";
    pub const VIEW: &str = "vcs.v1.view";
    pub const OP: &str = "vcs.v1.op";
    pub const DICT: &str = "vcs.v1.dict";
    pub const REVIEW: &str = "vcs.v1.review";
    pub const XORB: &str = "vcs.v1.xorb";
    pub const JOURNAL: &str = "vcs.v1.journal";
    pub const RAWDESC: &str = "vcs.v1.rawdesc";
}

pub fn hasher(ctx: &str) -> blake3::Hasher {
    blake3::Hasher::new_keyed(&blake3::derive_key(ctx, b"studio-vcs-v1"))
}
pub fn hash_domain(ctx: &str, bytes: &[u8]) -> Hash32 {
    Hash32(*hasher(ctx).update(bytes).finalize().as_bytes())
}
impl std::fmt::Display for Hash32 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

pub fn canonical_path(path: &str) -> Result<String> {
    if path.contains(['\\', '\0', ':']) || path.split('/').any(|s| matches!(s, "" | "." | "..")) {
        return Err(Error::other("invalid repository path"));
    }
    Ok(path.nfc().case_fold().nfc().collect())
}

// The v1 schema admits only integer, byte and text keys. Compare encoded
// bytes directly (RFC 8949 core deterministic order, not length-first).
fn normalize(v: &mut Value, depth: usize) -> Result<()> {
    if depth > 32 {
        return Err(Error::other("CBOR nesting limit"));
    }
    match v {
        Value::Map(entries) => {
            let mut sorted = std::collections::BTreeMap::new();
            for (k, mut value) in std::mem::take(entries) {
                if !matches!(k, Value::Integer(_) | Value::Bytes(_) | Value::Text(_)) {
                    return Err(Error::other("invalid key"));
                }
                normalize(&mut value, depth + 1)?;
                let mut key = vec![];
                ciborium::into_writer(&k, &mut key).map_err(Error::other)?;
                if sorted.insert(key, (k, value)).is_some() {
                    return Err(Error::other("duplicate key"));
                }
            }
            entries.extend(sorted.into_values());
        }
        Value::Array(a) => {
            for x in a {
                normalize(x, depth + 1)?
            }
        }
        Value::Integer(_) | Value::Bytes(_) | Value::Text(_) | Value::Bool(_) | Value::Null => {}
        _ => return Err(Error::other("unsupported CBOR type")),
    }
    Ok(())
}
pub fn encode(mut v: Value) -> Result<Vec<u8>> {
    normalize(&mut v, 0)?;
    let mut out = vec![];
    ciborium::into_writer(&v, &mut out).map_err(Error::other)?;
    Ok(out)
}
pub fn validate(bytes: &[u8]) -> Result<()> {
    let v: Value =
        ciborium::de::from_reader_with_recursion_limit(bytes, 40).map_err(Error::other)?;
    if encode(v)? != bytes {
        return Err(Error::other("noncanonical CBOR"));
    }
    Ok(())
}
