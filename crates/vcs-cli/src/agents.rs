use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use vcs_proto::Task;

fn overlaps(tasks: &[Task]) -> Value {
    let mut map: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for t in tasks {
        for p in &t.paths {
            map.entry(p).or_default().push(&t.id);
        }
    }
    map.retain(|_, ids| ids.len() > 1);
    json!(map)
}

pub fn dispatch(s: &Store, l: &mut Local, a: &[String]) -> Result<()> {
    let remote = Remote::new(&l.remote)?;
    let mut q = Request::default();
    let arg = |n: usize| a.get(n).cloned().context("missing task argument");
    let op = match a[0].as_str() {
        "integration" => {
            let result = integrate(s, l, &remote, a)?;
            ensure!(result["clean"] == true, "integration conflict: {result}");
            println!("{result}");
            return Ok(());
        }
        "conflicts" => {
            ensure!(
                a.len() == 2 && a[1] == "--potential",
                "conflicts --potential"
            );
            "list".into()
        }
        _ => arg(1)?,
    };
    if op == "get" {
        q.key = arg(2)?;
    } else if op != "list" {
        q.key = arg(2)?;
        q.base = arg(3)?;
    }
    match op.as_str() {
        "get" => ensure!(a.len() == 3, "task get ID"),
        "list" => ensure!(a.len() == 2, "task list"),
        "start" | "update" => {
            ensure!(
                a.len() > 6 && a[5] == "--",
                "task start ID TTL TITLE -- FILE... or task update ID VERSION TTL -- FILE..."
            );
            if op == "start" {
                q.base = "new".into();
                q.session = arg(3)?;
                q.text = arg(4)?;
            } else {
                q.session = arg(4)?;
            }
            q.paths = a[6..].to_vec();
        }
        "close" => ensure!(a.len() == 4, "task close ID VERSION"),
        "request" | "attach" => {
            ensure!(
                a.len() == if op == "request" { 5 } else { 4 }
                    && l.view.at + 1 == l.view.stack.len(),
                "task request ID VERSION REVIEWER from saved tip"
            );
            if op == "request" {
                q.text = arg(4)?;
            }
            q.paths = vec![l.view.current().change.clone(), l.view.current().id()?];
        }
        "verdict" => {
            ensure!(
                a.len() == 7,
                "task verdict ID VERSION REVIEW_DIGEST pass|changes NOTE"
            );
            q.paths = vec![arg(4)?];
            q.session = arg(5)?;
            q.text = arg(6)?;
        }
        _ => bail!("task start|update|list|get|attach|request|verdict|close"),
    }
    let r = remote.call(l, &format!("tasks/{op}"), q, &[])?;
    if op == "list" {
        let conflicts = overlaps(&r.tasks);
        if a[0] == "conflicts" {
            println!("{conflicts}");
        } else {
            println!("{}", json!({"tasks":r.tasks,"overlaps":conflicts}));
        }
    } else {
        let task = r.tasks.first().context("missing task")?;
        let mut result = json!(task);
        if matches!(op.as_str(), "attach" | "request") {
            // Publication is already durable. A failed advisory check must
            // never turn into an apparent failed mutation or trigger retries.
            let checks = (|| -> Result<Value> {
                let board = remote.call(l, "tasks/list", Request::default(), &[])?;
                ensure!(
                    board
                        .tasks
                        .iter()
                        .any(|t| t.id == task.id && t.version == task.version && !t.stale),
                    "task changed during integration"
                );
                let mut check = vec![
                    "integration".to_string(),
                    "check".to_string(),
                    task.id.clone(),
                ];
                check.extend(
                    board
                        .tasks
                        .iter()
                        .filter(|t| t.id != task.id && !t.stale && !t.tip.is_empty())
                        .map(|t| t.id.clone()),
                );
                if check.len() == 3 {
                    return Ok(json!({"state":"no_peers"}));
                }
                if check.len() > 18 {
                    return Ok(json!({"state":"choose_subset","count":check.len()-2}));
                }
                let value = integrate(s, l, &remote, &check)?;
                ensure!(
                    value["inputs"][0]["revision"] == task.revision,
                    "task changed during integration"
                );
                Ok(value)
            })();
            result["integration"] =
                checks.unwrap_or_else(|e| json!({"state":"unavailable","reason":e.to_string()}));
        }
        println!("{result}");
    }
    Ok(())
}

// Integrate immutable submitted trees on the same stream base. Never advance a
// local stack, publish a synthetic revision, or execute code from the checkout.
fn integrate(s: &Store, l: &mut Local, remote: &Remote, a: &[String]) -> Result<Value> {
    let build = a.get(1).is_some_and(|op| op == "build");
    let start = if build { 3 } else { 2 };
    ensure!(
        a.len() >= start + 2 && (build || a[1] == "check"),
        "integration check TASK TASK... or integration build NEW_DIR TASK TASK..."
    );
    let r = remote.call(
        l,
        "tasks/snapshot",
        Request {
            paths: a[start..].to_vec(),
            ..Default::default()
        },
        &[],
    )?;
    ensure!(
        r.stack.len() == a.len() - start
            && r.tasks.len() == r.stack.len()
            && r.task_deletes.len() == r.stack.len(),
        "incomplete integration snapshot"
    );
    let base = l.view.stack[0].clone();
    let mut combined = base.clone();
    let mut checked = 0;
    let mut files = BTreeMap::<String, Vec<String>>::new();
    let mut blocked = None;
    for ((t, mut c), deleted) in r.tasks.iter().zip(r.stack).zip(r.task_deletes) {
        checked += 1;
        let mut needed = BTreeSet::new();
        for path in c.tree.keys().chain(deleted.iter()) {
            let owners = files.entry(path.clone()).or_default();
            if !owners.is_empty() {
                // Fetch only small, overlapping inputs eligible for a three-way merge.
                for tree in [&base.tree, &combined.tree, &c.tree] {
                    if let Some(blob) = tree.lookup(path)?
                        && blob.size() <= 4 << 20
                    {
                        needed.extend(blob.chunks.iter().map(|(id, _)| id.clone()));
                    }
                }
            }
            owners.push(t.id.clone());
        }
        remote.hydrate(s, l, needed)?;
        c.tree = base.tree.patched(&c.tree, &deleted)?;
        ensure!(c.id()? == t.revision, "stale task revision");
        combined = vcs_dag::rebase(s, &base, &combined, &c)?;
        if !combined.conflicts.is_empty() {
            blocked = Some(&t.id);
            break;
        }
        vcs_worktree::validate(&combined.tree)?;
    }
    files.retain(|_, v| v.len() > 1);
    let clean = blocked.is_none();
    let result = json!({"clean":clean,"checked":checked,"base":base.id()?,"inputs":r.tasks.iter().map(|t|json!({"id":t.id,"revision":t.revision})).collect::<Vec<_>>(),"overlaps":files,"blocked_at":blocked,"conflicts":combined.conflicts.keys().collect::<Vec<_>>()});
    if !clean {
        return Ok(result);
    }
    if build {
        let dest = Path::new(&a[2]);
        let parent = dest.parent().context("provide a new sibling directory")?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        ensure!(
            !parent
                .canonicalize()?
                .ancestors()
                .any(|d| d.join(".vcs").exists()),
            "use a destination outside workspaces"
        );
        remote.fetch(s, l, &combined)?;
        fs::create_dir(dest)?;
        fs::create_dir(dest.join(".vcs"))?;
        let mut view = View::init()?;
        view.stack[1] = combined;
        checkout(dest, s, &View::init()?, &view)?;
        atomic(
            &dest.join(".vcs/integration.json"),
            &serde_json::to_vec(&result)?,
        )?;
    }
    Ok(result)
}

pub fn context(s: &Store, l: &mut Local, a: &[String]) -> Result<()> {
    let path = a
        .get(1)
        .context("context PATH [--budget BYTES] [--online]")?;
    let key = valid(path)?;
    let mut budget = 4096usize;
    let mut flags = a[2..].iter();
    let mut online = false;
    while let Some(flag) = flags.next() {
        match flag.as_str() {
            "--budget" => budget = flags.next().context("missing byte count")?.parse()?,
            "--online" => online = true,
            _ => bail!("unknown context flag"),
        }
    }
    ensure!(
        (256..=1048576).contains(&budget),
        "budget must be 256..1048576 bytes"
    );
    let mut entries = vec![];
    if online {
        let remote = Remote::new(&l.remote)?;
        for task in remote.call(l, "tasks/list", Request::default(), &[])?.tasks {
            if task.paths.contains(&key) {
                entries.push(json!({"task":task.id,"owner":task.owner,"tip":task.tip,"stale":task.stale,"reviewer":task.reviewer}));
            }
        }
        let locks = remote.call(l, "locks/list", Request::default(), &[])?.locks;
        if let Some((owner, _)) = locks.get(&key) {
            entries.push(json!({"lock":owner}));
        }
    }

    if a[0] == "context" {
        for pair in l.view.stack[..=l.view.at].windows(2).rev() {
            let c = &pair[1];
            if pair[0].tree.get(path) != c.tree.get(path) {
                entries.push(json!({"change":c.change,"author":c.author,"message":c.message}));
            }
        }
        if online {
            let history = Remote::new(&l.remote)?.call(
                l,
                "history",
                Request {
                    key: path.into(),
                    text: "context-v1".into(),
                    ..Default::default()
                },
                &[],
            )?;
            entries.extend(history.keys.into_iter().map(|line| json!({"landed":line})));
        }
        let tree = &l.view.current().tree;
        if tree.contains_key(path) {
            for dep in assets::closure(s, tree, path)? {
                if &dep != path {
                    entries.push(json!({"dependency":dep}));
                }
            }
        }
    } else {
        for (k, b) in &l.view.current().tree {
            if k == path
                || !matches!(
                    k.rsplit('.').next(),
                    Some("tscn" | "tres" | "gd" | "godot" | "gdshader" | "import")
                )
            {
                continue;
            }
            if b.size() > 4 << 20 {
                entries.push(json!({"skipped":k}));
                continue;
            }
            let Ok(bytes) = b.load(s) else {
                entries.push(json!({"skipped":k}));
                continue;
            };
            if String::from_utf8_lossy(&bytes)
                .split("res://")
                .skip(1)
                .any(|v| v.split(['"', '\'', '\r', '\n']).next() == Some(path))
            {
                entries.push(json!({"referenced_by":k}));
            }
        }
    }
    let mut result = json!({"path":path,"online":online,"truncated":false,"entries":[]});
    let mut size = serde_json::to_vec(&result)?.len();
    ensure!(size < budget, "path exceeds budget");
    for entry in entries {
        size += serde_json::to_vec(&entry)?.len() + 1;
        if size >= budget {
            result["truncated"] = json!(true);
            break;
        }
        result["entries"].as_array_mut().unwrap().push(entry);
    }
    println!("{result}");
    Ok(())
}
