//! Keep independent preimages until the workspace's transaction ID is durable.
use super::*;
use vcs_store::{decode, encode, random, sync};

type Delta = BTreeMap<String, (Option<String>, Option<String>)>;

fn identity(b: &Blob) -> String {
    if cfg!(unix) && b.executable {
        format!("+x:{}", b.id)
    } else {
        b.id.clone()
    }
}
pub(super) fn prepare(
    root: &Path,
    old: &Tree,
    new: &Tree,
    keys: &BTreeSet<String>,
) -> Result<String> {
    let dir = root.join(".vcs");
    let id = random();
    let backup = dir.join(format!("rollback-{id}"));
    fs::create_dir(&backup)?;
    let mut entries = Delta::new();
    let mut copies = vec![];
    for (i, k) in keys.iter().enumerate() {
        if let Some(blob) = old.get(k) {
            let copy = backup.join(i.to_string());
            reflink_copy::reflink_or_copy(safe(root, k)?, &copy)?;
            guard(&copy, Some(blob))?;
            copies.push(copy);
        }
        entries.insert(
            k.clone(),
            (old.get(k).map(identity), new.get(k).map(identity)),
        );
    }
    flush_files(&copies)?;
    sync(&backup)?;
    atomic(&dir.join("checkout.intent"), &encode(&(&id, entries))?)?;
    Ok(id)
}

pub fn recover(root: &Path, committed: &str) -> Result<()> {
    let dir = root.join(".vcs");
    let marker = dir.join("checkout.intent");
    if !marker.try_exists()? {
        return Ok(());
    }
    let (id, entries): (String, Delta) = decode(&fs::read(&marker)?)?;
    ensure!(id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()));
    let backup = dir.join(format!("rollback-{id}"));
    if committed != id {
        for (i, (k, (old, new))) in entries.iter().enumerate() {
            let path = safe(root, k)?;
            let current = if path.try_exists()? {
                Some(identity(&capture(&path, None)?))
            } else {
                None
            };
            if &current == old {
                continue;
            }
            ensure!(
                &current == new,
                "checkout interrupted: preserve your newer edit to {k} elsewhere and restore the expected version before retrying. Backups: {}",
                backup.display()
            );
            if let Some(expected) = old {
                let source = backup.join(i.to_string());
                ensure!(
                    identity(&capture(&source, None)?) == *expected,
                    "damaged recovery copy"
                );
                let tmp = tempfile::tempdir_in(&dir)?;
                let copy = tmp.path().join("original");
                reflink_copy::reflink_or_copy(source, &copy)?;
                fs::File::open(&copy)?.sync_all()?;
                fs::create_dir_all(path.parent().unwrap())?;
                fs::rename(copy, &path)?;
            } else {
                fs::remove_file(&path)?;
            }
            sync(path.parent().unwrap())?;
        }
        eprintln!("Rolled back interrupted checkout");
    }
    fs::remove_file(marker)?;
    sync(&dir)?;
    fs::remove_dir_all(backup)?;
    Ok(())
}

#[test]
fn interrupted_switch() -> Result<()> {
    let d = tempfile::tempdir()?;
    let root = d.path();
    fs::create_dir(root.join(".vcs"))?;
    let a = root.join("a");
    let b = root.join("b");
    let c = root.join("c");
    fs::write(&a, "old")?;
    fs::write(&b, "deleted")?;
    let old = Tree::from([
        ("a".into(), Blob::preview(b"old")?),
        ("b".into(), Blob::preview(b"deleted")?),
    ]);
    let new = Tree::from([
        ("a".into(), Blob::preview(b"new")?),
        ("c".into(), Blob::preview(b"created")?),
    ]);
    for commit in [false, true] {
        let id = prepare(root, &old, &new, &changes(&old, &new))?;
        fs::remove_file(&b)?;
        fs::write(&c, "created")?;
        fs::write(&a, "post-crash")?;
        assert!(recover(root, "").is_err());
        assert_eq!(fs::read(&a)?, b"post-crash");
        fs::write(&a, "new")?;
        recover(root, if commit { &id } else { "" })?;
        recover(root, "")?;
        assert_eq!(b.exists(), !commit);
        assert_eq!(c.exists(), commit);
        assert_eq!(fs::read(&a)?, if commit { b"new" } else { b"old" });
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn interrupt(point: &str) {
    if std::env::var("STACK_TEST_CHECKOUT_STOP").as_deref() == Ok(point) {
        std::process::exit(77)
    }
}

#[test]
fn interrupted_child() -> Result<()> {
    let Some(root) = std::env::var_os("STACK_TEST_CHECKOUT_ROOT") else {
        return Ok(());
    };
    let root = Path::new(&root);
    let mut store = Store::open(&root.join(".vcs"))?;
    let mut before = View::init()?;
    let mut after = before.clone();
    for k in ["a.gd", "b.gd", "c.gd", "nested/d.gd"] {
        let key = format!("world/{k}");
        if k != "a.gd" {
            before
                .edit()
                .tree
                .insert(key.clone(), Blob::preview(b"old")?);
        }
        if k != "b.gd" {
            after.edit().tree.insert(key, Blob::preview(b"new")?);
        }
    }
    let mut committed = String::new();
    transition(root, &store, &before, &after, &mut committed)?;
    store.commit(&committed)?;
    interrupt("committed");
    panic!("missing checkout interruption")
}

#[test]
fn checkout_crash_matrix() -> Result<()> {
    for stop in ["staged", "intent", "partial", "published", "committed"] {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let dir = root.join(".vcs");
        fs::create_dir_all(root.join("world/nested"))?;
        for k in ["b.gd", "c.gd", "nested/d.gd"] {
            fs::write(root.join("world").join(k), "old")?;
        }
        {
            let mut store = Store::open(&dir)?;
            store.commit(&String::new())?;
            store.clean()?;
        }
        let status = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", "recovery::interrupted_child"])
            .env("STACK_TEST_CHECKOUT_ROOT", root)
            .env("STACK_TEST_CHECKOUT_STOP", stop)
            .status()?;
        assert_eq!(status.code(), Some(77), "{stop}");
        let store = Store::open(&dir)?;
        let transaction: String = store.state()?;
        recover(root, &transaction)?;
        recover(root, &transaction)?;
        let committed = stop == "committed";
        let world = root.join("world");
        assert_eq!(world.join("a.gd").exists(), committed, "{stop}");
        assert_eq!(world.join("b.gd").exists(), !committed, "{stop}");
        for k in ["c.gd", "nested/d.gd"] {
            assert_eq!(
                fs::read_to_string(world.join(k))?,
                if committed { "new" } else { "old" },
                "{stop}"
            );
        }
        assert!(!dir.join("checkout.intent").exists());
    }
    Ok(())
}
