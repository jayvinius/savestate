use super::*;
fn lines(s: &Store, c: &Commit, path: &str) -> Result<String> {
    let b = c.tree.lookup(path)?.context("anchor path missing")?;
    ensure!(b.size() <= 4 << 20, "anchor file too large");
    let text = String::from_utf8(b.load(s)?)?;
    ensure!(!text.contains('\0'), "binary line");
    Ok(text)
}
pub fn create(s: &Store, c: &Commit, path: &str, line: usize) -> Result<Anchor> {
    ensure!(line > 0);
    let text = lines(s, c, path)?;
    let content = text.lines().nth(line - 1).context("missing line")?;
    ensure!(
        !content.trim().is_empty() && content.len() <= 8192,
        "invalid anchor"
    );
    Ok(Anchor {
        path: path.into(),
        line,
        content: content.into(),
        blob: c
            .tree
            .lookup(path)?
            .context("anchor path missing")?
            .id
            .clone(),
    })
}
pub fn display(s: &Store, c: &Commit, e: &Event) -> String {
    let Some(a) = &e.anchor else {
        return e.text.clone();
    };
    let path = if matches!(c.tree.lookup(&a.path), Ok(Some(_))) {
        Some(&a.path)
    } else {
        let mut matches = c.tree.iter().filter(|(_, b)| b.id == a.blob);
        let first = matches.next();
        first.filter(|_| matches.next().is_none()).map(|(k, _)| k)
    };
    let location = path
        .and_then(|k| {
            if c.tree.lookup(k).ok()??.id == a.blob {
                return Some(format!("{k}:{}", a.line));
            }
            let text = lines(s, c, k).ok()?;
            let mut found = text.lines().enumerate().filter(|(_, t)| *t == a.content);
            let (n, _) = found.next()?;
            found.next().is_none().then(|| format!("{k}:{}", n + 1))
        })
        .unwrap_or_else(|| format!("outdated {}:{}", a.path, a.line));
    format!("{location} · {}", e.text)
}
