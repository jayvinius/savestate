mod agents;
mod assets;
mod history;
mod machine;
mod pending;
mod record_preview;
mod review_stack;
use anyhow::{Context, Result, bail, ensure};
use std::{collections::BTreeSet, env, fs, path::Path};
use vcs_client::{Remote, review_html};
use vcs_dag::{Commit, Local, View, assign, changes};
use vcs_proto::Request;
use vcs_store::{Store, atomic};
use vcs_worktree::{checkout, safe, scan, valid, watch};

fn snapshot(root: &Path, s: &Store, l: &mut Local) -> Result<()> {
    let prev = l.view.current().clone();
    let t = scan(root, s, &l.view, &l.tracked, true)?;
    for k in prev.conflicts.keys() {
        ensure!(prev.tree.get(k) == t.get(k), "use resolve for {k}")
    }
    l.view.edit().tree = t;
    l.view.restack(s, prev)
}
fn save(s: &mut Store, l: &mut Local, linked: Option<&str>) -> Result<()> {
    l.switch(linked)?;
    s.commit(l)?;
    l.switch(linked)
}
fn stack_version(l: &Local) -> Result<String> {
    let ids = l
        .view
        .stack
        .iter()
        .map(Commit::id)
        .collect::<Result<Vec<_>>>()?;
    Ok(vcs_store::digest(
        "publish-stack-v1",
        &vcs_store::encode(&(&l.remote, &l.incarnation, &l.pending.stream, ids))?,
    ))
}
fn main() -> Result<()> {
    let mut args: Vec<String> = env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "-C") {
        env::set_current_dir(args.get(1).context("missing project root")?)?;
        args.drain(0..2);
    }
    if args.first().is_some_and(|s| s == "--json") {
        return machine::envelope(&args[1..]);
    }
    if args.first().is_some_and(|s| s == "mcp") {
        return machine::serve(&args[1..]);
    }
    if args.first().is_some_and(|s| s == "stack") {
        args.remove(0);
    }
    if args.first().is_some_and(|x| x == "record") && args.get(1).is_some_and(|x| x == "--stdin") {
        ensure!(
            args.len() == 2 || (args.len() > 3 && args[2] == "--"),
            "record --stdin [-- FILE...]"
        );
        use std::io::{BufRead, Write};
        // Do not hold a workspace lock while waiting for the editor. A reply
        // acknowledges one durable layer. Stop at the first failed command.
        for line in std::io::stdin().lock().lines() {
            let message: String =
                serde_json::from_str(&line?).context("expected one JSON string per line")?;
            let mut request = vec!["record".into(), message];
            request.extend_from_slice(&args[2..]);
            execute(request)?;
            std::io::stdout().flush()?;
        }
        return Ok(());
    }
    execute(args)
}
fn execute(args: Vec<String>) -> Result<()> {
    if args.is_empty() || args[0] == "--help" {
        println!(
            "Stacksave · offline-first version control
Use vcs [-C project] [--json] <command>
Agents    task start/update/list/get/attach/request/verdict/close, conflicts --potential, context PATH --budget BYTES, impact PATH
          workspace agent DEST [-- PATH...], integration check|build, mcp [--write], record --once KEY --expect DIGEST MESSAGE -- FILE...
          admin enroll-agent USER PUBLIC_KEY coder|reviewer TTL_SECONDS
Local     init, track, status, diff, snapshot, describe, log, new, undo, redo, op log
Studio    checkpoint, share, shelves, receive, stream, fetch-file, agent, dependencies, focus
History   branch, switch, tag, cherry-pick, revert, history, label, labels, fetch-revision
Changes   pending, change, stage, move, unstage, hunks, staged, capture, shelve, unshelve, drop-shelf, submit --only NAME
Stacks    record-preview -- FILE..., record MESSAGE [-- FILE...], record --stdin [-- FILE...], reorder, layers, show [--stack], export, prev, next, edit, split, squash, absorb, restack, resolve, restore
Files     workspace, sparse, watch, offline, pin, evict, unpin, gc, fsck
Review    inbox, review --stack TIP [--since-last], approve --stack TIP --layers 1,3-5 | --all
Identity  keygen NEW_FILE, admin enroll USER PUBLIC_KEY, admin offboard USER
Cluster   admin status [--json], admin replace-voter OLD_ID --fenced
Team      clone, remote, pull, submit, review, approve, revoke, comment, abandon,
          ci, land, locks, lock, unlock, admin, web-login, graft-recover"
        );
        return Ok(());
    }
    let mut args = args;
    let once = if args.first().is_some_and(|s| s == "record")
        && args.get(1).is_some_and(|s| s == "--once")
    {
        ensure!(
            args.get(3).is_some_and(|s| s == "--expect") && (1..=128).contains(&args[2].len()),
            "record --once KEY --expect DIGEST MESSAGE -- FILE..."
        );
        let key = args[2].clone();
        args.drain(1..3);
        Some((
            key,
            vcs_store::digest("once-record", &vcs_store::encode(&args)?),
        ))
    } else {
        None
    };
    let arg = |i: usize| args.get(i).map(String::as_str).context("missing argument");
    let cmd = arg(0)?;
    let root = env::current_dir()?;
    if cmd == "keygen" {
        use std::io::Write;
        let path = root.join(arg(1)?);
        ensure!(args.len() == 2, "keygen NEW_FILE");
        ensure!(
            !path
                .parent()
                .context("missing parent")?
                .canonicalize()?
                .ancestors()
                .any(|p| p.join(".vcs").exists() || p.join(".git").exists()),
            "keep the private key outside your repository"
        );
        let mut opts = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.create_new(true).write(true).open(&path)?;
        let (secret, public) = vcs_proto::keypair();
        file.write_all(secret.as_bytes())?;
        file.sync_all()?;
        vcs_store::sync(path.parent().context("missing parent")?)?;
        println!("{public}");
        return Ok(());
    }
    let dir = root.join(".vcs");
    let link = dir.join("shared");
    let link_key = link.is_file().then(|| root.to_string_lossy().to_string());
    let linked = link_key.as_deref();
    let repo = if linked.is_some() {
        std::path::PathBuf::from(fs::read_to_string(&link)?)
    } else {
        dir.clone()
    };
    if cmd == "init" || cmd == "clone" {
        ensure!(!dir.exists(), "already initialized");
        fs::create_dir(&dir)?;
    } else {
        ensure!(repo.join("journal").exists(), "run from repository root")
    }
    if matches!(cmd, "agent" | "watch") {
        ensure!(linked.is_none(), "watch runs in primary workspace");
        return watch(&root);
    }
    if args.len() == 1
        && matches!(cmd, "status" | "pending")
        && !dir.join("checkout.intent").exists()
    {
        if let Some(text) = vcs_worktree::cached_status(&root, cmd == "pending") {
            print!("{text}");
            return Ok(());
        }
    }
    let mut s = if matches!(
        cmd,
        "show" | "layers" | "record-preview" | "status" | "pending"
    ) && !dir.join("checkout.intent").exists()
    {
        Store::inspect(&repo)?
    } else if cmd == "record"
        && once.is_none()
        && linked.is_none()
        && !dir.join("checkout.intent").exists()
    {
        Store::open_record(&repo)?
    } else {
        Store::open(&repo)?
    };
    let mut l = Local::load(&s)?;
    l.switch(linked)?;
    vcs_worktree::recover(&root, &l.pending.transaction)?;
    if l.device.is_empty() {
        l.device = vcs_store::random();
    }
    if cmd == "init" || cmd == "clone" {
        l.view = View::init()?;
        save(&mut s, &mut l, linked)?;
        if cmd == "init" {
            println!("Initialized {}", root.display());
            return s.clean();
        }
    }
    ensure!(!l.view.stack.is_empty(), "uninitialized");
    let mut before = l.view.clone();
    let mut transition = false;
    let mut record = false;
    let mut persist = true;
    let clean = |l: &Local, s: &Store| -> Result<()> {
        ensure!(
            scan(&root, s, &l.view, &l.tracked, false)? == l.view.current().tree,
            "snapshot dirty files first"
        );
        Ok(())
    };
    match cmd {
        "task" | "conflicts" | "integration" => agents::dispatch(&s, &mut l, &args)?,
        "context" | "impact" => {
            agents::context(&s, &mut l, &args)?;
            persist = args.iter().any(|v| v == "--online");
        }
        "admin" if arg(1).ok() == Some("enroll-agent") => {
            ensure!(
                args.len() == 6,
                "admin enroll-agent USER PUBLIC_KEY coder|reviewer TTL_SECONDS"
            );
            Remote::new(&l.remote)?.call(
                &mut l,
                "admin/enroll-agent",
                Request {
                    key: arg(2)?.into(),
                    text: arg(3)?.into(),
                    base: arg(4)?.into(),
                    session: arg(5)?.into(),
                    ..Default::default()
                },
                &[],
            )?;
        }
        "checkpoint" => {
            ensure!(linked.is_none(), "run checkpoint in primary workspace");
            println!("removed {} metadata packs", s.checkpoint(&l)?);
            persist = false;
        }
        "shelves" | "share" | "receive" => {
            let remote = Remote::new(&l.remote)?;
            match cmd {
                "shelves" => {
                    for key in remote
                        .call(&mut l, "shelves/list", Request::default(), &[])?
                        .keys
                    {
                        println!("{key}");
                    }
                }
                "share" => {
                    let key = arg(1)?;
                    let value = l
                        .pending
                        .shelves
                        .get(key)
                        .context("shelve NAME first")?
                        .clone();
                    remote.share(&s, &mut l, key, value)?;
                    println!("{}/{key}", remote.user);
                }
                _ => {
                    let key = arg(1)?;
                    let name = args.get(2).map(String::as_str).unwrap_or(key);
                    ensure!(!l.pending.shelves.contains_key(name), "local shelf exists");
                    let shelf = remote
                        .call(
                            &mut l,
                            "shelves/get",
                            Request {
                                key: key.into(),
                                ..Default::default()
                            },
                            &[],
                        )?
                        .shelf
                        .context("missing shelf")?;
                    let mut ids = BTreeSet::new();
                    shelf.live(&mut ids);
                    remote.hydrate(&s, &mut l, ids)?;
                    l.pending.shelves.insert(name.into(), shelf);
                }
            }
        }
        "stream" => {
            let remote = Remote::new(&l.remote)?;
            match args.get(1).map(String::as_str).unwrap_or("list") {
                "list" => {
                    for name in remote
                        .call(&mut l, "streams/list", Request::default(), &[])?
                        .keys
                    {
                        let active = if l.pending.stream.is_empty() {
                            "main"
                        } else {
                            &l.pending.stream
                        };
                        println!("{} {name}", if active == name { "*" } else { " " });
                    }
                }
                "create" => {
                    remote.call(
                        &mut l,
                        "streams/create",
                        Request {
                            key: arg(2)?.into(),
                            ..Default::default()
                        },
                        &[],
                    )?;
                }
                "switch" => {
                    clean(&l, &s)?;
                    ensure!(
                        l.view.stack.len() == 2
                            && l.view.current().tree == l.view.stack[0].tree
                            && l.pending
                                .groups
                                .values()
                                .all(|g| g.base.is_empty() && g.files.is_empty()),
                        "land or shelve changes first"
                    );
                    let name = arg(2)?;
                    let mut head = remote
                        .call(
                            &mut l,
                            "fetch/meta",
                            Request {
                                stream: name.into(),
                                ..Default::default()
                            },
                            &[],
                        )?
                        .main
                        .context("missing head")?;
                    remote.fetch(&s, &mut l, &head)?;
                    head.tree = head.tree.partition()?;
                    let branch = if l.pending.branch.is_empty() {
                        "default"
                    } else {
                        &l.pending.branch
                    };
                    let log_key = |stream: &str| format!("stream/{stream}/{branch}");
                    let old_log = (
                        std::mem::take(&mut l.undo),
                        std::mem::take(&mut l.ops),
                        std::mem::take(&mut l.frontier),
                    );
                    l.pending.logs.insert(log_key(&l.pending.stream), old_log);
                    l.pending.stream = if name == "main" {
                        String::new()
                    } else {
                        name.into()
                    };
                    (l.undo, l.ops, l.frontier) = l
                        .pending
                        .logs
                        .remove(&log_key(&l.pending.stream))
                        .unwrap_or_default();
                    l.view.stack = vec![head.clone(), Commit::new(&head, "Working copy".into())?];
                    l.view.at = 1;
                    l.pending.redo.clear();
                    transition = true;
                }
                _ => bail!("stream list|create NAME|switch NAME"),
            }
        }
        "fetch-file" => {
            let key = arg(1)?;
            let path = arg(2)?;
            safe(&root, path)?;
            let remote = Remote::new(&l.remote)?;
            let c = remote
                .call(
                    &mut l,
                    "revision",
                    Request {
                        key: key.into(),
                        paths: vec![path.into()],
                        ..Default::default()
                    },
                    &[],
                )?
                .main
                .context("no historical file")?;
            ensure!(c.tree.len() == 1 && c.tree.contains_key(path));
            remote.fetch(&s, &mut l, &c)?;
            let blob = &c.tree[path];
            let dest = Path::new(arg(3)?);
            ensure!(!dest.exists(), "choose a new destination");
            vcs_worktree::restore(&s, blob, &root.join(dest))?;
        }
        "dependencies" | "focus" => {
            let keys = assets::closure(&s, &l.view.current().tree, arg(1)?)?;
            for k in &keys {
                println!("{k}");
            }
            if cmd == "focus" {
                clean(&l, &s)?;
                l.view.sparse = keys;
                transition = true;
                record = true;
            } else {
                persist = false
            }
        }
        "pending" => {
            pending::list(&root, &s, &l)?;
            persist = false;
        }
        "change" => {
            let name = arg(1)?;
            pending::name_ok(name)?;
            ensure!(!l.pending.groups.contains_key(name), "name already used");
            l.pending.groups.entry(name.into()).or_default();
        }
        "stage" | "unstage" | "hunks" => {
            pending::stage(&root, &s, &mut l, &args)?;
            persist = cmd != "hunks";
        }
        "move" => {
            let target = arg(1)?;
            let path = arg(2)?;
            pending::name_ok(target)?;
            let source = l
                .pending
                .groups
                .values_mut()
                .find(|g| g.base.contains_key(path) || g.files.contains_key(path))
                .context("path isn't staged")?;
            let related = assets::companions(path)
                .into_iter()
                .filter(|p| source.base.contains_key(p) || source.files.contains_key(p))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|p| (p.clone(), source.base.remove(&p), source.files.remove(&p)))
                .collect::<Vec<_>>();
            let base = source.base.remove(path);
            let file = source.files.remove(path);
            let dest = l.pending.groups.entry(target.into()).or_default();
            for (p, b, f) in related {
                assign(&mut dest.base, p.clone(), b);
                assign(&mut dest.files, p, f);
            }
            assign(&mut dest.base, path.into(), base);
            assign(&mut dest.files, path.into(), file);
        }
        "staged" => {
            let g = l
                .pending
                .groups
                .get(arg(1)?)
                .context("unknown changelist")?;
            if args.get(2).is_some_and(|x| x == "--version") {
                println!("{}", pending::version(&l, arg(1)?)?);
            }
            for k in changes(&g.base, &g.files) {
                print!(
                    "{}",
                    vcs_dag::patch(&s, &k, g.base.get(&k), g.files.get(&k))?
                );
            }
            persist = false;
        }
        "compare" => {
            let k = arg(1)?;
            let path = safe(&root, k)?;
            ensure!(l.view.visible(k), "hidden path");
            let staged = args
                .get(2)
                .map(|name| l.pending.groups.get(name).context("unknown changelist"))
                .transpose()?;
            let old = staged
                .map(|g| &g.base)
                .unwrap_or(&l.view.current().tree)
                .get(k)
                .context("no previous version")?;
            let ext = path
                .extension()
                .and_then(|x| x.to_str())
                .context("missing extension")?;
            ensure!(
                matches!(
                    ext,
                    "tres" | "res" | "material" | "anim" | "png" | "jpg" | "jpeg" | "webp" | "wav"
                ),
                "select a Godot resource"
            );
            let new = if let Some(group) = staged {
                group.files.get(k).context("deleted file")?.clone()
            } else {
                vcs_worktree::capture(&path, Some(&s))?
            };
            for (label, blob) in [("before", old), ("after", &new)] {
                vcs_worktree::restore(&s, blob, &dir.join(format!("{label}.{ext}")))?;
            }
            persist = false;
        }
        "shelve" | "unshelve" => {
            pending::shelf(&root, &mut s, &mut l, linked, arg(1)?, cmd == "unshelve")?
        }
        "drop-shelf" => {
            l.pending.shelves.remove(arg(1)?).context("unknown shelf")?;
        }
        "capture" => {
            pending::capture(&mut l, arg(1)?)?;
            record = true;
        }
        "track" => {
            for k in &args[1..] {
                if k == "." {
                    l.tracked
                        .extend(scan(&root, &s, &l.view, &l.tracked, false)?.into_keys())
                } else {
                    safe(&root, k)?;
                    ensure!(
                        l.view.visible(k),
                        "outside sparse checkout, run vcs sparse add {k:?} before tracking it"
                    );
                    l.tracked.insert(k.clone());
                }
            }
        }
        "record-preview" => {
            ensure!(
                args.get(1).is_some_and(|x| x == "--"),
                "record-preview -- FILE..."
            );
            record_preview::show(&root, &s, &l, &args[2..])?;
            persist = false;
        }
        "record" => {
            if let Some((key, hash)) = &once
                && let Some((prior, id)) = l.pending.recorded.get(key)
            {
                ensure!(
                    prior == hash,
                    "idempotency key reused with different content"
                );
                println!("{id}");
                return Ok(());
            }
            ensure!(
                l.view.at + 1 == l.view.stack.len(),
                "move to the tip before recording a new layer"
            );
            ensure!(
                l.view.current().conflicts.is_empty(),
                "resolve conflicts first"
            );
            let checked = args.get(1).is_some_and(|x| x == "--expect");
            let (message, end) = if checked {
                ensure!(
                    args.len() >= 6 && args[4] == "--",
                    "record --expect DIGEST MESSAGE -- FILE..."
                );
                (args[3].clone(), 4)
            } else {
                let end = args.iter().position(|s| s == "--").unwrap_or(args.len());
                (args[1..end].join(" "), end)
            };
            ensure!(!message.trim().is_empty(), "record MESSAGE [-- FILE...]");
            let parent = l.view.current();
            if parent.message == "Working copy" && parent.tree == l.view.stack[l.view.at - 1].tree {
                if let Ok(user) = env::var("STACK_USER") {
                    l.view.edit().author = user;
                }
                l.view.edit().message = message;
            } else {
                l.view.stack.push(Commit::new(parent, message)?);
                l.view.at += 1;
            }
            if end < args.len() {
                let tree =
                    vcs_worktree::selected(&root, &s, &l.view, &l.tracked, &args[end + 1..])?;
                if checked {
                    let actual = record_preview::token(&s, &l, &before, &tree, &args[end + 1..])?;
                    ensure!(
                        actual == args[2],
                        "selection or stack changed, preview the layer again"
                    );
                }
                l.view.edit().tree = tree;
            } else {
                snapshot(&root, &s, &mut l)?;
                ensure!(
                    l.view.current().tree != l.view.stack[l.view.at - 1].tree,
                    "no changes to record"
                );
            }
            if let Some((key, hash)) = &once {
                l.pending
                    .recorded
                    .insert(key.clone(), (hash.clone(), l.view.current().change.clone()));
            }
            record = true;
        }
        "snapshot" | "describe" | "commit" | "new" => {
            snapshot(&root, &s, &mut l)?;
            let old = l.view.current().clone();
            if cmd == "new" {
                let at = l.view.at;
                if arg(1).ok() == Some("--before") {
                    let c = Commit::new(&l.view.stack[at - 1], "Inserted".into())?;
                    l.view.stack.insert(at, c);
                    let prev = l.view.stack[at - 1].clone();
                    l.view.restack(&s, prev)?;
                    before.stack[at] = old;
                    transition = true;
                } else {
                    let c = Commit::new(
                        &old,
                        args[1..].join(" ").trim_start_matches("--after").to_owned(),
                    )?;
                    l.view.at += 1;
                    l.view.stack.insert(l.view.at, c);
                    l.view.restack(&s, old)?;
                }
            } else if args.len() > 1 {
                l.view.edit().message = args[1..].join(" ");
                l.view.restack(&s, old)?
            }
            record = true;
            println!("{}", l.view.current().change);
        }
        "status" | "diff" => {
            let mut t = scan(&root, &s, &l.view, &l.tracked, false)?;
            let prev = if cmd == "diff" {
                &l.view.stack[l.view.at.saturating_sub(1)].tree
            } else {
                &l.view.current().tree
            };
            let json = cmd == "status" && arg(1).ok() == Some("--json");
            let mut rows = vec![];
            for k in changes(prev, &t) {
                if json {
                    rows.push(serde_json::json!({"path":k,"status":if !prev.contains_key(&k){"A"}else if !t.contains_key(&k){"D"}else{"M"}}));
                    continue;
                }
                if cmd == "diff" {
                    let mut dirty = None;
                    if t.contains_key(&k) && t.get(&k) != l.view.current().tree.get(&k) {
                        let path = safe(&root, &k)?;
                        if path.metadata()?.len() > 4 << 20 {
                            let saved = vcs_worktree::capture(&path, Some(&s))?;
                            ensure!(saved.id == t[&k].id, "concurrent edit");
                            t.insert(k.clone(), saved);
                        } else {
                            let b = fs::read(&path)?;
                            ensure!(
                                vcs_store::digest("vcs.file", &b) == t[&k].id,
                                "concurrent edit"
                            );
                            let mut preview = vcs_dag::Blob::preview(&b)?;
                            preview.executable = t[&k].executable;
                            t.insert(k.clone(), preview);
                            dirty = Some(b);
                        }
                    }
                    print!(
                        "{}",
                        vcs_dag::preview_patch(&s, &k, prev.get(&k), t.get(&k), dirty)?
                    );
                    continue;
                }
                println!(
                    "{} {k}",
                    if !prev.contains_key(&k) {
                        "A"
                    } else if !t.contains_key(&k) {
                        "D"
                    } else {
                        "M"
                    }
                )
            }
            for k in l.view.current().conflicts.keys() {
                if json {
                    rows.push(serde_json::json!({"path":k,"status":"U"}));
                } else {
                    println!("U {k}")
                }
            }
            if json {
                println!("{}", serde_json::to_string(&rows)?);
            }
            persist = false;
        }
        "log" => {
            for (i, c) in l.view.stack.iter().enumerate().rev() {
                println!(
                    "{} {} {}",
                    if i == l.view.at { "@" } else { "-" },
                    if i == 0 { "main" } else { &c.change },
                    c.message
                )
            }
            persist = false
        }
        "op" => {
            for op in l.ops.iter().rev() {
                println!("{} {} {}", op.id()?, op.timestamp, op.description);
            }
            persist = false
        }
        "undo" => {
            clean(&l, &s)?;
            let (name, view) = l.undo.pop().context("nothing to undo")?;
            l.pending.redo.push((
                name,
                std::mem::replace(&mut l.view, view),
                l.ops.pop().context("missing operation")?,
            ));
            transition = true;
        }
        "redo" => {
            clean(&l, &s)?;
            let (name, view, op) = l.pending.redo.pop().context("nothing to redo")?;
            l.undo.push((name, std::mem::replace(&mut l.view, view)));
            l.ops.push(op);
            transition = true
        }
        "edit" | "prev" | "next" => {
            clean(&l, &s)?;
            l.view.at = match cmd {
                "prev" => l.view.at.saturating_sub(1),
                "next" => l.view.at + 1,
                _ => {
                    let id = arg(1)?;
                    l.view
                        .stack
                        .iter()
                        .position(|c| c.change == id)
                        .context("unknown change")?
                }
            };
            ensure!(
                l.view.at > 0 && l.view.at < l.view.stack.len(),
                "end of stack"
            );
            record = true;
            transition = true;
        }
        "split" => {
            snapshot(&root, &s, &mut l)?;
            let at = l.view.at;
            let old = l.view.current().clone();
            let parent = l.view.stack[at - 1].clone();
            ensure!(args.len() > 1);
            for k in &args[1..] {
                ensure!(
                    changes(&parent.tree, &old.tree).contains(k),
                    "unchanged path"
                );
                assign(
                    &mut l.view.edit().tree,
                    k.clone(),
                    parent.tree.get(k).cloned(),
                )
            }
            let mut c = Commit::new(l.view.current(), "Split".into())?;
            c.tree = old.tree.clone();
            l.view.at += 1;
            l.view.stack.insert(at + 1, c);
            l.view.restack(&s, old)?;
            record = true;
        }
        "squash" => {
            ensure!(l.view.at > 1);
            snapshot(&root, &s, &mut l)?;
            let old = l.view.stack.remove(l.view.at);
            ensure!(old.conflicts.is_empty());
            l.view.at -= 1;
            l.view.edit().tree = old.tree.clone();
            l.view.restack(&s, old)?;
            record = true
        }
        "absorb" => {
            let t = scan(&root, &s, &l.view, &l.tracked, true)?;
            let at = l.view.at;
            for k in changes(&l.view.current().tree, &t) {
                let owner = (1..=at)
                    .rev()
                    .find(|&i| l.view.stack[i].tree.get(&k) != l.view.stack[i - 1].tree.get(&k))
                    .unwrap_or(at);
                l.view.at = owner;
                let old = l.view.current().clone();
                assign(&mut l.view.edit().tree, k.clone(), t.get(&k).cloned());
                l.view.restack(&s, old)?;
            }
            l.view.at = at;
            record = true
        }
        "restack" | "pull" => {
            clean(&l, &s)?;
            let remote = Remote::new(&l.remote)?;
            let r = remote.call(&mut l, "fetch/delta", Request::default(), &[])?;
            let mut c = r.main.context("missing head")?;
            remote.fetch(&s, &mut l, &c)?;
            if r.message == "delta-v1" {
                c.tree = l.view.stack[0].tree.patched(&c.tree, &r.keys)?;
                vcs_worktree::validate(&c.tree)?;
            } else {
                c.tree = c.tree.partition()?;
            }
            let old = std::mem::replace(&mut l.view.stack[0], c);
            let at = l.view.at;
            l.view.at = 0;
            l.view.restack(&s, old)?;
            l.view.at = at;
            transition = true;
            record = true
        }
        "resolve" => {
            let k = arg(1)?;
            ensure!(l.view.current().conflicts.contains_key(k));
            let old = l.view.current().clone();
            let t = scan(&root, &s, &l.view, &l.tracked, true)?;
            l.view.edit().conflicts.remove(k);
            assign(&mut l.view.edit().tree, k.to_owned(), t.get(k).cloned());
            l.view.restack(&s, old)?;
            record = true;
        }
        "show" if arg(1).ok() == Some("--stack") => {
            let first = match &args[2..] {
                [] => 1,
                [flag] if flag == "--version" => {
                    println!("{}", stack_version(&l)?);
                    1
                }
                [flag, n] if flag == "--from" => n.parse::<usize>()?,
                _ => bail!("show --stack [--version | --from LAYER]"),
            };
            ensure!(
                (1..l.view.stack.len()).contains(&first),
                "unknown layer {first}"
            );
            for (i, pair) in l.view.stack.windows(2).enumerate().skip(first - 1) {
                let (parent, c) = (&pair[0], &pair[1]);
                println!("\n[{}] {} · {}", i + 1, c.change, c.message);
                for k in changes(&parent.tree, &c.tree) {
                    print!(
                        "{}",
                        vcs_dag::patch(&s, &k, parent.tree.lookup(&k)?, c.tree.lookup(&k)?)?
                    );
                }
            }
            persist = false;
        }
        "show" => {
            let c = history::resolve(&l, arg(1)?)?;
            let parent = history::resolve(&l, &c.parent)?;
            for k in changes(&parent.tree, &c.tree) {
                print!(
                    "{}",
                    vcs_dag::patch(&s, &k, parent.tree.get(&k), c.tree.get(&k))?
                );
            }
            persist = false;
        }
        "layers" => {
            let rows=l.view.stack.iter().enumerate().map(|(i,c)|Ok(serde_json::json!({"position":i,"change":c.change,"revision":c.id()?,"message":c.message,"author":c.author,"active":l.view.at==i,"created_ms":c.created_ms}))).collect::<Result<Vec<_>>>()?;
            println!("{}", serde_json::to_string(&rows)?);
            persist = false;
        }
        "reorder" => {
            clean(&l, &s)?;
            history::reorder(&s, &mut l.view, arg(1)?, arg(2)?.parse()?)?;
            transition = true;
            record = true;
        }
        "export" => {
            let c = history::resolve(&l, arg(1)?)?;
            let dest = Path::new(arg(2)?);
            ensure!(c.conflicts.is_empty(), "resolve conflicts first");
            vcs_worktree::validate(&c.tree)?;
            let mut ids = BTreeSet::new();
            c.live(&mut ids);
            hydrate_promised(&s, &mut l, &ids)?;
            fs::create_dir(dest)?;
            for (k, b) in &c.tree {
                vcs_worktree::restore(&s, b, &safe(dest, k)?)?;
            }
        }
        "branch" | "switch" => {
            if args.len() == 1 && cmd == "branch" {
                println!(
                    "* {}",
                    if l.pending.branch.is_empty() {
                        "default"
                    } else {
                        &l.pending.branch
                    }
                );
                for name in l.pending.branches.keys() {
                    println!("  {name}");
                }
                persist = false;
            } else {
                clean(&l, &s)?;
                history::switch(&mut l, arg(1)?, cmd == "branch")?;
                transition = true;
            }
        }
        "tag" => {
            if args.len() == 1 {
                for (name, c) in &l.pending.tags {
                    println!("{name} {}", c.id()?);
                }
                persist = false;
            } else {
                let name = arg(1)?;
                pending::name_ok(name)?;
                ensure!(!l.pending.tags.contains_key(name), "immutable tag");
                ensure!(
                    l.view.current().conflicts.is_empty(),
                    "resolve conflicts first"
                );
                l.pending.tags.insert(name.into(), l.view.current().clone());
            }
        }
        "cherry-pick" | "revert" => {
            clean(&l, &s)?;
            history::pick(&s, &mut l, arg(1)?, cmd == "revert")?;
            transition = true;
            record = true;
        }
        "history" if arg(1).ok() == Some("--local") => {
            let path = args.get(2);
            for (i, c) in l.view.stack.iter().enumerate().rev() {
                if path.is_none_or(|k| {
                    c.tree.get(k) != i.checked_sub(1).and_then(|j| l.view.stack[j].tree.get(k))
                }) {
                    println!("{} {} {}", c.id()?, c.author, c.message);
                }
            }
            persist = false;
        }
        "history" | "label" | "labels" | "fetch-revision" => {
            let remote = Remote::new(&l.remote)?;
            let key = args.get(1).cloned().unwrap_or_default();
            let r = remote.call(
                &mut l,
                if cmd == "fetch-revision" {
                    "revision"
                } else {
                    cmd
                },
                Request {
                    key: key.clone(),
                    ..Default::default()
                },
                &[],
            )?;
            if let Some(c) = r.main {
                let id = c.id()?;
                ensure!(
                    l.pending.tags.get(&key).is_none_or(|old| old == &c),
                    "different local tag exists"
                );
                remote.fetch(&s, &mut l, &c)?;
                println!("{id}");
                l.pending.tags.insert(key, c);
            }
            for line in r.keys {
                println!("{line}");
            }
        }
        "restore" => {
            ensure!(
                args.len() == 2 || (args.len() == 4 && arg(2)? == "--from"),
                "restore PATH [--from REV]"
            );
            history::restore_file(
                &root,
                &mut s,
                &mut l,
                linked,
                arg(1)?,
                args.get(3).map(String::as_str),
            )?;
        }
        "sparse" => match arg(1)? {
            "list" => {
                println!("{:?}", l.view.sparse);
                persist = false
            }
            op => {
                ensure!(matches!(op, "add" | "remove"));
                clean(&l, &s)?;
                for p in &args[2..] {
                    valid(p)?;
                    if op == "add" {
                        l.view.sparse.insert(p.clone());
                    } else {
                        l.view.sparse.remove(p);
                    }
                }
                transition = true;
                record = true
            }
        },
        "workspace" => {
            ensure!(
                linked.is_none(),
                "manage workspaces from the primary checkout"
            );
            match arg(1)? {
                "list" => {
                    for (key, base) in &l.workspaces {
                        println!(
                            "{} {}",
                            key,
                            if base == &l.view.current().id()? {
                                "current"
                            } else {
                                "stale"
                            }
                        );
                    }
                    persist = false
                }
                "forget" => {
                    let dest = root.join(arg(2)?);
                    let key = dest
                        .canonicalize()
                        .unwrap_or(dest)
                        .to_string_lossy()
                        .to_string();
                    ensure!(l.workspaces.contains_key(&key), "unknown workspace");
                    if let Some(w) = l.siblings.get(&key) {
                        ensure!(
                            l.workspaces.get(&key) == Some(&w.view.current().id()?)
                                || args.iter().any(|v| v == "--force"),
                            "workspace has independent changes"
                        );
                    }
                    l.siblings.remove(&key);
                    l.workspaces.remove(&key);
                }
                op => {
                    let dest = root.join(arg(2)?);
                    let fresh = op == "agent";
                    let mut target = l.view.clone();
                    if fresh {
                        ensure!(
                            args.len() == 3 || (args.len() > 4 && arg(3)? == "--"),
                            "workspace agent DEST [-- PATH...]"
                        );
                        target.stack.truncate(1);
                        target
                            .stack
                            .push(Commit::new(&target.stack[0], "Working copy".into())?);
                        target.at = 1;
                        if args.len() > 4 {
                            target.sparse.clear();
                            for path in &args[4..] {
                                valid(path)?;
                                target.sparse.insert(path.clone());
                            }
                        }
                    }
                    if op == "add" || fresh {
                        ensure!(!dest.exists(), "destination exists");
                        ensure!(
                            !dest
                                .parent()
                                .context("missing parent")?
                                .canonicalize()?
                                .starts_with(&root),
                            "use a sibling directory"
                        );
                        fs::create_dir(dest.as_path())?;
                        fs::create_dir(dest.join(".vcs"))?;
                    }
                    let dest = dest.canonicalize()?;
                    let key = dest.to_string_lossy().to_string();
                    let old = if op == "add" || fresh {
                        ensure!(!l.siblings.contains_key(&key));
                        View::init()?
                    } else {
                        ensure!(op == "update-stale" && l.workspaces.contains_key(&key));
                        let w = &l.siblings[&key];
                        vcs_worktree::recover(&dest, &w.pending.transaction)?;
                        ensure!(
                            w.pending.branch.is_empty() || w.pending.branch == "default",
                            "switch linked workspace to default first"
                        );
                        let old = &w.view;
                        ensure!(
                            l.workspaces.get(&key) == Some(&old.current().id()?)
                                && scan(&dest, &s, old, &l.tracked, false)? == old.current().tree,
                            "workspace diverged"
                        );
                        old.clone()
                    };
                    let sibling = l.siblings.entry(key.clone()).or_default();
                    vcs_worktree::transition(
                        &dest,
                        &s,
                        &old,
                        &target,
                        &mut sibling.pending.transaction,
                    )?;
                    atomic(&dest.join(".vcs/state.db"), &vcs_store::encode(&target)?)?;
                    atomic(&dest.join(".vcs/shared"), dir.to_string_lossy().as_bytes())?;
                    if fresh || op == "add" {
                        sibling.pending.stream = l.pending.stream.clone();
                    }
                    sibling.view = target;
                    sibling.pending.redo.clear();
                    let tx = sibling.pending.transaction.clone();
                    l.workspaces.insert(key, sibling.view.current().id()?);
                    save(&mut s, &mut l, linked)?;
                    vcs_worktree::recover(&dest, &tx)?;
                    persist = false;
                }
            }
        }
        "evict" => {
            let pin = arg(1)?.to_string();
            let remote = Remote::new(&l.remote)?;
            let r = remote.call(
                &mut l,
                "pins/validate",
                Request {
                    key: pin.clone(),
                    ..Default::default()
                },
                &[],
            )?;
            let mut keep = l.offline.clone();
            l.pending.keep_local(&mut keep);
            for w in l.siblings.values() {
                w.view.current().live(&mut keep);
                w.pending.live(&mut keep);
            }
            for (k, b) in &l.view.current().tree {
                if l.view.visible(k) {
                    keep.extend(b.chunks.iter().map(|x| x.0.clone()));
                }
            }
            for id in r.keys {
                if !keep.contains(&id) {
                    l.promised.entry(id).or_insert(pin.clone());
                }
            }
            save(&mut s, &mut l, linked)?;
            let mut live = l.live();
            live.retain(|id| l.promised.get(id) != Some(&pin) || keep.contains(id));
            for id in l.promised.keys() {
                if s.locate(id)?.is_none() {
                    live.remove(id);
                }
            }
            println!("reclaimed {} packs", s.gc(&live)?);
            for (path, b) in &l.view.current().tree {
                if !l.view.visible(path) && b.chunks.iter().any(|x| !live.contains(&x.0)) {
                    vcs_store::hash(&b.id)?;
                    let cache = s.root.join("cache").join(&b.id);
                    if cache.is_file() {
                        fs::remove_file(cache)?
                    }
                }
            }
        }
        "offline" => match arg(1)? {
            "prepare" => {
                let mut ids = BTreeSet::new();
                if args.iter().any(|a| a == "--stack") {
                    for c in &l.view.stack {
                        c.live(&mut ids)
                    }
                } else {
                    let mut selected = l.view.current().clone();
                    selected.tree.retain(|k, _| l.view.visible(k));
                    selected.live(&mut ids)
                }
                if let Some(i) = args.iter().position(|a| a == "--undo-depth") {
                    for (_, v) in l.undo.iter().rev().take(arg(i + 1)?.parse()?) {
                        v.current().live(&mut ids)
                    }
                }
                hydrate_promised(&s, &mut l, &ids)?;
                for id in &ids {
                    ensure!(s.locate(id)?.is_some(), "missing chunk {id}")
                }
                s.scrub()?;
                l.offline = ids;
            }
            "status" => {
                for id in &l.offline {
                    ensure!(s.locate(id)?.is_some())
                }
                println!("{} pinned chunks", l.offline.len());
                persist = false
            }
            _ => bail!("unknown offline command"),
        },
        "fsck" => {
            if args.iter().any(|x| x == "--deep") {
                let path = dir.join("stat-index");
                if path.exists() {
                    fs::remove_file(path)?;
                }
                let tree = scan(&root, &s, &l.view, &l.tracked, false)?;
                println!(
                    "{} workspace differences",
                    changes(&tree, &l.view.current().tree).len()
                );
            }
            if args.iter().any(|a| a == "--rebuild-index") {
                s.rebuild()?
            }
            s.scrub()?;
            for id in l.live() {
                ensure!(
                    s.locate(&id)?.is_some() || l.promised.contains_key(&id),
                    "missing {id}"
                )
            }
            println!("verified {} packs", s.packs()?.len());
            persist = false
        }
        "gc" => {
            let mut live = l.live();
            for id in l.promised.keys() {
                if s.locate(id)?.is_none() {
                    live.remove(id);
                }
            }
            println!("reclaimed {} packs", s.gc(&live)?);
            persist = false
        }
        "remote" | "clone" | "graft-recover" => {
            let url = arg(1)?;
            let remote = Remote::new(url)?;
            if cmd == "graft-recover" {
                ensure!(
                    l.promised.is_empty(),
                    "hydrate promised data before changing hubs"
                );
                s.scrub()?;
                l.seen = 0;
                l.chain.clear();
                l.incarnation.clear();
                l.locks.clear()
            }
            ensure!(
                l.remote.is_empty() || l.remote == url || cmd == "graft-recover",
                "already connected"
            );
            let response = remote.call(
                &mut l,
                "handshake",
                Request {
                    text: if cmd == "clone" {
                        String::new()
                    } else {
                        "connect".into()
                    },
                    ..Default::default()
                },
                &[],
            )?;
            l.remote = url.into();
            if cmd == "clone" {
                let mut c = response.main.context("missing clone tree")?;
                if args.len() > 2 {
                    ensure!(
                        arg(2)? == "--sparse" && args.len() > 3,
                        "clone URL [--sparse PATH...]"
                    );
                    for p in &args[3..] {
                        valid(p)?;
                        l.view.sparse.insert(p.clone());
                    }
                    let pin = remote
                        .call(
                            &mut l,
                            "pins/acquire",
                            Request {
                                base: c.id()?,
                                ..Default::default()
                            },
                            &[],
                        )?
                        .message;
                    let mut subset = c.clone();
                    subset.tree.retain(|k, _| l.view.visible(k));
                    remote.fetch(&s, &mut l, &subset)?;
                    let mut all = BTreeSet::new();
                    c.live(&mut all);
                    for id in all {
                        if s.locate(&id)?.is_none() {
                            l.promised.insert(id, pin.clone());
                        }
                    }
                    println!("sparse clone pin {pin}");
                } else {
                    remote.fetch(&s, &mut l, &c)?;
                }
                c.tree = c.tree.partition()?;
                l.view.stack = vec![c.clone(), Commit::new(&c, "Working copy".into())?];
                transition = true;
            }
        }
        "submit" | "land" => {
            let remote = Remote::new(&l.remote)?;
            if cmd == "submit" {
                match args.get(1).map(String::as_str) {
                    Some("--only") => {
                        ensure!(
                            (args.len() == 3 || (args.len() == 5 && arg(3)? == "--expect"))
                                && l.view.stack.len() == 2
                                && l.view.current().tree == l.view.stack[0].tree,
                            "submit --only NAME requires an empty local stack. Use capture NAME and submit --stack for dependent changes"
                        );
                        if args.len() == 5 {
                            ensure!(
                                pending::version(&l, arg(2)?)? == arg(4)?,
                                "selection changed, review the diff again"
                            );
                        }
                        pending::capture(&mut l, arg(2)?)?;
                        l.record("submit selection", before.clone(), vcs_proto::now())?;
                    }
                    Some("--stack") if args.len() == 2 => {}
                    Some("--stack") if args.len() == 4 && arg(2)? == "--expect" => {
                        ensure!(
                            stack_version(&l)? == arg(3)?,
                            "saved stack changed, inspect it again"
                        );
                    }
                    None | Some("--land" | "--all") if args.len() <= 2 => {
                        ensure!(
                            !l.pending.selective || arg(1).ok() == Some("--all"),
                            "selective workspace: use submit --only NAME, submit --stack, or submit --all for the whole workspace"
                        );
                        ensure!(
                            l.pending
                                .groups
                                .values()
                                .all(|g| g.base.is_empty() && g.files.is_empty()),
                            "use submit --only NAME or submit --stack"
                        );
                        snapshot(&root, &s, &mut l)?;
                        l.record("submit snapshot", before.clone(), vcs_proto::now())?;
                        save(&mut s, &mut l, linked)?;
                    }
                    _ => bail!("submit [--only NAME | --stack | --all | --land]"),
                }
                remote.submit(&s, &mut l)?;
                save(&mut s, &mut l, linked)?;
            }
            if cmd == "land" || arg(1).ok() == Some("--land") {
                let end = if cmd == "land" && arg(1).ok() == Some("--expect") {
                    ensure!(
                        args.len() == 3 && stack_version(&l)? == arg(2)?,
                        "saved stack changed, inspect it again"
                    );
                    l.view.stack.len() - 1
                } else if cmd == "land" && args.len() > 1 {
                    ensure!(args.len() == 2, "land [COUNT | --expect VERSION]");
                    arg(1)?.parse()?
                } else {
                    l.view.stack.len() - 1
                };
                ensure!(
                    (1..l.view.stack.len()).contains(&end) && l.view.at >= end,
                    "select a change in the landing prefix or above"
                );
                if l.view.at == end && end + 1 < l.view.stack.len() {
                    clean(&l, &s)?;
                }
                let paths = l.view.stack[1..=end]
                    .iter()
                    .map(|c| Ok(format!("{}:{}", c.change, c.id()?)))
                    .collect::<Result<_>>()?;
                remote.call(
                    &mut l,
                    "land",
                    Request {
                        paths,
                        text: "refs-v1".into(),
                        ..Default::default()
                    },
                    &[],
                )?;
                let c = l.view.stack[end].clone();
                l.pending.redo.clear();
                l.view.stack.drain(0..end);
                l.view.at -= end;
                if l.view.at == 0 {
                    if l.view.stack.len() == 1 {
                        l.view.stack.push(Commit::new(&c, "Working copy".into())?)
                    }
                    l.view.at = 1;
                    transition = true;
                }
                println!("landed {end}");
            }
        }
        "ci" => {
            let remote = Remote::new(&l.remote)?;
            let key = arg(2)?.to_owned();
            match arg(1)? {
                "checkout" => {
                    let dest = Path::new(arg(3)?);
                    let r = remote.call(
                        &mut l,
                        "reviews/interdiff",
                        Request {
                            key,
                            ..Default::default()
                        },
                        &[],
                    )?;
                    let c = r.stack.first().context("unknown change")?;
                    remote.fetch(&s, &mut l, c)?;
                    fs::create_dir(dest)?;
                    for (k, b) in &c.tree {
                        vcs_worktree::restore(&s, b, &safe(dest, k)?)?;
                    }
                    println!("{}", c.id()?);
                }
                "report" => {
                    let base = arg(3)?.to_owned();
                    let status = arg(4)?;
                    ensure!(matches!(status, "pass" | "fail"));
                    remote.call(
                        &mut l,
                        "reviews/events",
                        Request {
                            key,
                            base,
                            text: format!("ci-{status} {}", args[5..].join(" ")),
                            ..Default::default()
                        },
                        &[],
                    )?;
                }
                _ => bail!("ci checkout CHANGE DEST | ci report CHANGE REV pass|fail [details]"),
            }
        }
        "web-login" => {
            let remote = Remote::new(&l.remote)?;
            let r = remote.call(&mut l, "web-login", Request::default(), &[])?;
            println!("{}/review/{}", remote.endpoint(), r.message);
        }
        "inbox" => {
            let r =
                Remote::new(&l.remote)?.call(&mut l, "reviews/inbox", Request::default(), &[])?;
            if args.get(1).is_some_and(|a| a == "--json") {
                println!("{}", serde_json::to_string(&r.keys)?);
            } else if r.keys.is_empty() {
                println!("No open stacks on this stream");
            } else {
                for row in r.keys {
                    println!("{row}");
                }
                println!("Open with vcs review --stack TIP");
            }
        }
        "review" | "approve" if arg(1).ok() == Some("--stack") => {
            review_stack::run(&dir, &mut l, &args)?
        }
        "review" | "approve" | "comment" | "revoke" | "abandon" => {
            let remote = Remote::new(&l.remote)?;
            let key = arg(1)?.to_string();
            let anchored = cmd == "comment" && arg(2).ok() == Some("--line");
            let r = if cmd == "approve" || anchored {
                vcs_proto::Reply {
                    reviewed_revision: Some(review_stack::revision(&dir, &key)?),
                    ..Default::default()
                }
            } else {
                remote.call(
                    &mut l,
                    "reviews/interdiff",
                    Request {
                        key: key.clone(),
                        text: "patch-v1".into(),
                        ..Default::default()
                    },
                    &[],
                )?
            };
            let revision = r.reviewed_revision.clone().context("missing revision")?;
            if cmd == "review" {
                let c = r.stack.first().context("missing review")?;
                println!("{} {} {} {:?}", c.change, c.message, r.message, r.keys);
                print!("{}", r.patch);
                let html = dir.join("review.html");
                review_html(&html, c, &r)?;
                println!("{}", html.display());
                if let Some(path) = args.get(2) {
                    let dest = root.join(path);
                    ensure!(!dest.exists());
                    fs::create_dir_all(dest.join(".vcs"))?;
                    let mut v = View::init()?;
                    let mut subset = c.clone();
                    subset.tree.retain(|k, _| r.keys.contains(k));
                    remote.fetch(&s, &mut l, &subset)?;
                    v.stack[1] = subset;
                    checkout(&dest, &s, &View::init()?, &v)?
                }
                review_stack::remember(&dir, [(key, revision)])?;
            } else {
                if anchored {
                    ensure!(
                        valid(arg(3)?).is_ok() && arg(4)?.parse::<usize>()? > 0 && args.len() > 5,
                        "comment ID --line PATH LINE TEXT"
                    );
                }
                remote.call(
                    &mut l,
                    "reviews/events",
                    Request {
                        key,
                        base: revision,
                        paths: if anchored {
                            args[3..5].to_vec()
                        } else {
                            vec![]
                        },
                        text: if anchored {
                            format!("comment {}", args[5..].join(" "))
                        } else {
                            format!("{} {}", cmd, args[2..].join(" "))
                        },
                        ..Default::default()
                    },
                    &[],
                )?;
            }
        }
        "admin" if arg(1)? == "status" => {
            let json = args.len() == 3 && arg(2)? == "--json";
            ensure!(args.len() == 2 || json, "admin status [--json]");
            let remote = Remote::new(&l.remote)?;
            let endpoints = remote.voter_status();
            let read = if endpoints.values().any(Option::is_some) {
                remote
                    .call(
                        &mut l,
                        "handshake",
                        Request {
                            text: "connect".into(),
                            ..Default::default()
                        },
                        &[],
                    )
                    .map(|r| r.seq)
            } else {
                Err(anyhow::anyhow!("no cluster endpoint reported membership"))
            };
            if json {
                println!(
                    "{}",
                    serde_json::json!({"endpoints":endpoints,"quorum_read":read.is_ok(),"sequence":read.as_ref().ok()})
                );
            } else {
                for (url, row) in endpoints {
                    if let Some(m) = row {
                        let members = (1..)
                            .map_while(|i| m.get(&format!("voter{i}")))
                            .map(u64::to_string)
                            .collect::<Vec<_>>()
                            .join(", ");
                        println!(
                            "{url}  voter {}  leader {}  applied {}  members [{members}]  quorum {}",
                            m["node"], m["leader"], m["applied"], m["quorum"]
                        );
                        if let Some(count) = m.get("storage_nodes").filter(|n| **n > 0) {
                            println!(
                                "  {count} storage write destinations, {} retired",
                                m.get("storage_retired").copied().unwrap_or(0)
                            );
                            if let Some(slot) = m.get("storage_draining").filter(|s| **s > 0) {
                                println!(
                                    "  Draining store{slot}, keep it online until retirement completes"
                                );
                            }
                        }
                        if let Some(interval) = m.get("storage_interval") {
                            if *interval == 0
                                && m.get("storage_draining").copied().unwrap_or(0) == 0
                            {
                                println!("  Automatic storage repair disabled");
                            } else {
                                if m["storage_failed"] != 0 {
                                    println!("  Storage scan failed, inspect leader logs");
                                }
                                if m["storage_running"] != 0 {
                                    println!("  Storage scan in progress");
                                }
                                if let (Some(nodes), Some(scanned)) =
                                    (m.get("storage_nodes"), m.get("storage_scanned_nodes"))
                                    && nodes != scanned
                                {
                                    println!(
                                        "  Waiting for a full scan of the current storage pool"
                                    );
                                } else if m["storage_last"] != 0 {
                                    println!(
                                        "  Last storage scan at Unix time {}  {} checked  {} repaired  {} below target  {} unavailable",
                                        m["storage_last"],
                                        m["storage_checked"],
                                        m["storage_repaired"],
                                        m["storage_degraded"],
                                        m["storage_unavailable"]
                                    );
                                    if let Some(n) = m.get("storage_placed").filter(|n| **n > 0) {
                                        println!("  {n} extra copies placed on preferred servers");
                                    }
                                } else {
                                    println!("  Waiting for first complete storage scan");
                                }
                            }
                        }
                        if m["retiring"] > 0 {
                            println!("  Replacement pending for voter {}", m["retiring"]);
                        }
                    } else {
                        println!("{url}  unavailable or incompatible");
                    }
                }
                if let Ok(seq) = &read {
                    println!("Quorum read verified at journal sequence {seq}");
                }
            }
            read.context("could not verify quorum read")?;
            persist = false;
        }
        "admin" if arg(1)? == "replace-voter" => {
            ensure!(
                args.len() == 4 && arg(3)? == "--fenced",
                "admin replace-voter OLD_ID --fenced (permanently isolate the failed machine first)"
            );
            let id = arg(2)?.parse::<u64>()?;
            ensure!(id > 0, "invalid voter");
            let remote = Remote::new(&l.remote)?;
            let reply = remote.call(
                &mut l,
                "admin/replace-voter",
                Request {
                    key: id.to_string(),
                    text: "fenced".into(),
                    ..Default::default()
                },
                &[],
            )?;
            eprintln!(
                "Replacement staged on {}. Move the directory once, then run vcs-server doctor on the new disk before serving.",
                remote.endpoint()
            );
            println!("{}", reply.message);
        }
        "admin" if matches!(arg(1)?, "enroll" | "offboard") => {
            let enroll = arg(1)? == "enroll";
            ensure!(
                args.len() == if enroll { 4 } else { 3 },
                "admin enroll USER PUBLIC_KEY or admin offboard USER"
            );
            let remote = Remote::new(&l.remote)?;
            remote.call(
                &mut l,
                if enroll {
                    "admin/enroll"
                } else {
                    "admin/offboard"
                },
                Request {
                    key: arg(2)?.into(),
                    text: args.get(3).cloned().unwrap_or_default(),
                    ..Default::default()
                },
                &[],
            )?;
            println!("{} {}", args[1], args[2]);
        }
        "locks" | "lock" | "rebind" | "unlock" | "pin" | "unpin" | "admin" => {
            let remote = Remote::new(&l.remote)?;
            if cmd == "unpin" {
                let key = arg(1)?;
                let ids = l
                    .promised
                    .iter()
                    .filter(|(_, v)| v.as_str() == key)
                    .map(|(k, _)| k.clone())
                    .collect();
                hydrate_promised(&s, &mut l, &ids)?;
                s.scrub()?;
                save(&mut s, &mut l, linked)?;
            }
            let op = match cmd {
                "locks" => "locks/list",
                "lock" => "locks/acquire",
                "rebind" => "locks/rebind",
                "unlock" => "locks/release",
                "pin" => "pins/acquire",
                "unpin" => "pins/release",
                _ => match arg(1)? {
                    "backup" => "admin/backup",
                    "scrub" => "admin/scrub",
                    "gc" => "admin/gc",
                    _ => bail!("unknown admin command"),
                },
            };
            let r = remote.call(
                &mut l,
                op,
                Request {
                    paths: args[1..]
                        .iter()
                        .filter(|x| *x != "--force")
                        .cloned()
                        .collect(),
                    force: args.iter().any(|x| x == "--force"),
                    key: args.get(1).cloned().unwrap_or_default(),
                    ..Default::default()
                },
                &[],
            )?;
            if matches!(cmd, "lock" | "rebind" | "unlock") {
                for p in args[1..].iter().filter(|x| *x != "--force") {
                    let k = valid(p)?;
                    if matches!(cmd, "lock" | "rebind") {
                        l.locks.insert(k.clone(), r.locks[&k].1);
                    } else {
                        l.locks.remove(&k);
                    }
                }
            }
            if cmd == "admin" && op == "admin/backup" {
                println!("{}", r.message);
            } else if cmd == "locks" && arg(1).ok() == Some("--inspect") {
                let k = valid(arg(2)?)?;
                println!(
                    "{}",
                    serde_json::json!({"owner":r.locks.get(&k).map(|x|&x.0),"exclusive":r.keys.iter().any(|x|Some(x.as_str())==k.rsplit('.').next())})
                );
            } else if cmd == "locks" && args.get(1).is_some_and(|x| x == "--json") {
                println!("{}", serde_json::to_string(&r.locks)?);
            } else {
                println!("{} {:?}", r.message, r.locks);
            }
        }
        _ => bail!("unknown command {cmd}"),
    }
    if transition {
        let mut ids = BTreeSet::new();
        for (k, b) in &l.view.current().tree {
            if l.view.visible(k) {
                ids.extend(b.chunks.iter().map(|x| x.0.clone()));
            }
        }
        hydrate_promised(&s, &mut l, &ids)?;
        vcs_worktree::transition(&root, &s, &before, &l.view, &mut l.pending.transaction)?
    }
    let tip_edit = once.is_none()
        && linked.is_none()
        && record
        && !transition
        && before.at + 1 == before.stack.len()
        && matches!(cmd, "new" | "record" | "snapshot" | "describe" | "commit");
    if record {
        l.record(cmd, before, vcs_proto::now())?;
    }
    if persist {
        l.pending.selective |= !l.pending.groups.is_empty();
        if tip_edit {
            l.save_tip(&mut s)?
        } else {
            save(&mut s, &mut l, linked)?
        }
    }
    vcs_worktree::recover(&root, &l.pending.transaction)?;
    s.clean()?;
    if cmd == "record" {
        println!("{}", l.view.current().change);
    }
    Ok(())
}

fn hydrate_promised(s: &Store, l: &mut Local, ids: &BTreeSet<String>) -> Result<()> {
    let required: BTreeSet<_> = ids
        .iter()
        .filter(|k| l.promised.contains_key(*k))
        .cloned()
        .collect();
    if !required.is_empty() {
        Remote::new(&l.remote)?.hydrate(s, l, required.clone())?;
        for k in required {
            ensure!(s.locate(&k)?.is_some(), "missing promised chunk");
            l.promised.remove(&k);
        }
    }
    Ok(())
}
