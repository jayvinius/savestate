use super::*;
use vcs_dag::Tree;
pub fn companions(path: &str) -> Vec<String> {
    let base = path
        .strip_suffix(".import")
        .or_else(|| path.strip_suffix(".uid"))
        .unwrap_or(path);
    if base == path {
        vec![format!("{base}.import"), format!("{base}.uid")]
    } else {
        vec![base.to_owned()]
    }
}
pub fn closure(s: &Store, tree: &Tree, entry: &str) -> Result<BTreeSet<String>> {
    let mut todo = vec![entry.trim_start_matches("res://").to_owned()];
    if tree.contains_key("project.godot") {
        todo.push("project.godot".into());
    }
    let mut seen = BTreeSet::new();
    while let Some(k) = todo.pop() {
        valid(&k)?;
        if !seen.insert(k.clone()) {
            continue;
        }
        let b = tree
            .get(&k)
            .with_context(|| format!("missing resource {k}"))?;
        for companion in companions(&k) {
            if tree.contains_key(&companion) {
                todo.push(companion)
            }
        }
        if !matches!(
            k.rsplit('.').next(),
            Some("gd" | "tscn" | "tres" | "godot" | "gdshader" | "import")
        ) {
            continue;
        }
        let bytes = b
            .load(s)
            .with_context(|| format!("hydrate {k} before computing dependencies"))?;
        for part in std::str::from_utf8(&bytes)?.split("res://").skip(1) {
            let path = part.split(['"', '\'', '\n', '\r']).next().unwrap();
            if path.is_empty() || path.starts_with(".godot/") {
                continue;
            }
            if tree.contains_key(path) {
                todo.push(path.into())
            } else if k.ends_with(".tscn") || k.ends_with(".tres") {
                bail!("missing dependency {path} in {k}")
            }
        }
    }
    Ok(seen)
}
