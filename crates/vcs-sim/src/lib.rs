//! Deterministic state transitions over real temporary repositories.
#[cfg(test)]
mod tests {
    use anyhow::Result;
    use proptest::prelude::*;
    use std::{collections::BTreeSet, fs};
    use tempfile::tempdir;
    use vcs_dag::{Blob, Commit, merge_ref, prolly, rebase};
    use vcs_store::{Store, digest};
    use vcs_worktree::{valid, validate};
    proptest! {
     #![proptest_config(ProptestConfig::with_cases(80))]
     #[test]
     fn ancestry(base in any::<u32>(), next in any::<u32>()){
     let b=Some(base);let v=Some(next);
     prop_assert_eq!(merge_ref(&b,&None,&b).unwrap(),None);
     prop_assert_eq!(merge_ref(&b,&b,&None).unwrap(),None);
     prop_assert_eq!(merge_ref(&b,&v,&b).unwrap(),merge_ref(&b,&b,&v).unwrap());
     }
     #[test]
     fn manifest(seed in 1u64..50000,idx in 0usize..1030){
     let mut v:Vec<_>=(0..1030u64).map(|n|(digest("test",&(n+seed).to_le_bytes()),n+1)).collect();
     let expected=prolly(&v).unwrap();
     v[idx].1+=1;prop_assert_ne!(&expected,&prolly(&v).unwrap());
     v[idx].1-=1;prop_assert_eq!(expected,prolly(&v).unwrap());
     }
    }
    #[test]
    fn rebuild_after_unmarked_exit() -> Result<()> {
        let tmp = tempdir()?;
        let root = tmp.path();
        let bytes = vec![9; 200000];
        {
            let mut s = Store::open(root)?;
            let chunks = s.ingest(&bytes)?;
            s.commit(&chunks)?;
            assert!(Store::open(root).is_err());
        }
        fs::remove_dir_all(root.join("control.lmdb"))?;
        fs::remove_dir_all(root.join("index.lmdb"))?;
        {
            let s = Store::open(root)?;
            let chunks: Vec<(String, u64)> = s.state()?;
            assert_eq!(s.read(&chunks)?, bytes);
        }
        fs::write(root.join("journal"), [])?;
        assert!(Store::open(root).is_err());
        Ok(())
    }
    #[test]
    fn crash_and_gc() -> Result<()> {
        let tmp = tempdir()?;
        let s = Store::open(tmp.path())?;
        let mut v = vec![42; 3 << 20];
        v[100] = 43;
        let chunks = s.ingest(&v)?;
        let keep = BTreeSet::from([chunks[0].0.clone()]);
        assert!(s.gc(&keep)? > 0);
        assert_eq!(s.read(&chunks[..1])?, v[..chunks[0].1 as usize]);
        assert!(s.read(&chunks).is_err());
        Ok(())
    }
    #[test]
    fn binary_conflicts_are_pointers() -> Result<()> {
        let tmp = tempdir()?;
        let s = Store::open(tmp.path())?;
        let mut base = Commit::default();
        base.tree.insert("x".into(), Blob::save(&s, &[0; 2000])?);
        let mut a = base.clone();
        let mut b = base.clone();
        a.tree.insert("x".into(), Blob::save(&s, &[1; 2000])?);
        b.tree.insert("x".into(), Blob::save(&s, &[2; 2000])?);
        let c = rebase(&s, &base, &a, &b)?;
        assert_eq!(c.conflicts["x"][1], Some(a.tree["x"].clone()));
        Ok(())
    }
    #[test]
    fn path_safety() -> Result<()> {
        for path in [
            "../art",
            "A/.VCS/key",
            ".git/hooks/pre-commit",
            "CON.png",
            "x:NUL",
            "c/..",
            "dir/COM4",
            "C:/hi",
            "a\\b",
            "d.",
            "x\0y",
        ] {
            assert!(valid(path).is_err(), "{path}")
        }
        let tmp = tempdir()?;
        let s = Store::open(tmp.path())?;
        let b = Blob::save(&s, b"x")?;
        for pair in [
            ["A", "a"],
            ["É", "e\u{301}"],
            ["a", "A/x"],
            ["foo/a", "FOO/b"],
        ] {
            assert!(
                validate(
                    &pair
                        .into_iter()
                        .map(|k| (k.to_string(), b.clone()))
                        .collect()
                )
                .is_err()
            )
        }
        Ok(())
    }
}
#[cfg(test)]
mod interleaving {
    use anyhow::Result;
    use std::collections::BTreeSet;
    use tempfile::tempdir;
    use vcs_store::{Candidate, Store};
    #[test]
    fn reuse_after_mark_before_retirement() -> Result<()> {
        let tmp = tempdir()?;
        let s = Store::open(tmp.path())?;
        let data = vec![42; 85000];
        let chunks = s.ingest(&data)?;
        let mark = BTreeSet::new();
        let candidate = Candidate::prepare(tmp.path(), s.packs()?.remove(0), &mark)?.unwrap();
        let live = chunks.iter().map(|v| v.0.clone()).collect();
        assert!(!s.retire(candidate, &live)?);
        assert_eq!(s.read(&chunks)?, data);
        Ok(())
    }
}
