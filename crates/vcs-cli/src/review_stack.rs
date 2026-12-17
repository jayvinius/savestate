use super::*;
use vcs_proto::{ReviewBaseline, ReviewLayer};

fn selection(value: &str, count: usize) -> Result<BTreeSet<usize>> {
    let mut result = BTreeSet::new();
    for piece in value.split(',') {
        let (lo, hi) = piece.split_once('-').unwrap_or((piece, piece));
        let (lo, hi) = (lo.parse::<usize>()?, hi.parse::<usize>()?);
        ensure!(
            lo > 0 && lo <= hi && hi <= count,
            "layer must be between 1 and {count}"
        );
        for n in lo..=hi {
            ensure!(result.insert(n), "duplicate layer {n}");
        }
    }
    Ok(result)
}

pub(super) fn run(dir: &Path, l: &mut Local, args: &[String]) -> Result<()> {
    let remote = Remote::new(&l.remote)?;
    let key = args.get(2).context("provide the tip change ID")?.clone();
    let scope = vcs_store::encode(&(
        &l.incarnation,
        &l.remote,
        &l.pending.stream,
        &remote.user,
        &key,
    ))?;
    let namespace = vcs_store::digest("review-history", &scope);
    let history = dir.join(format!("review-history-{namespace}"));
    let receipt = dir.join(format!("stack-review-{}", namespace));
    if args[0] == "review" {
        let json = args.len() == 4 && args[3] == "--json";
        let since = args.len() == 4 && args[3] == "--since-last";
        ensure!(
            args.len() == 3 || json || since,
            "review --stack TIP [--json | --since-last]"
        );
        let mut baselines: Vec<ReviewBaseline> = if history.try_exists()? {
            serde_json::from_slice(&fs::read(&history)?)?
        } else {
            vec![]
        };
        baselines.truncate(2);
        let r = remote.call(
            l,
            "reviews/stack",
            Request {
                key,
                baselines: baselines.clone(),
                ..Default::default()
            },
            &[],
        )?;
        let digest = r.reviewed_revision.context("missing stack revision")?;
        ensure!(!r.layers.is_empty(), "empty stack");
        vcs_store::hash(&digest)?;
        ensure!(
            r.layers
                .iter()
                .all(|c| c.change.len() == 32 && c.change.bytes().all(|b| b.is_ascii_hexdigit())),
            "invalid change ID"
        );
        let mut ids = vec![];
        for (i, c) in r.layers.iter().enumerate() {
            ids.push(&c.revision);
            if json || since {
                continue;
            }
            println!(
                "\n[{}/{}] {} · {} · v{} · {} · {}",
                i + 1,
                r.layers.len(),
                c.change,
                c.message,
                c.version,
                c.author,
                status(c)
            );
            print!("{}", c.patch);
            for e in &c.events {
                if e.action == "comment" {
                    println!("{} · {}", e.user, e.text);
                }
            }
        }
        let html = dir.join("stack-review.html");
        atomic(
            &html,
            render(&r.layers, &r.patch, &r.message, &digest, &r.since_review).as_bytes(),
        )?;
        remember(
            dir,
            r.layers
                .iter()
                .map(|c| (c.change.clone(), c.revision.clone())),
        )?;
        atomic(&receipt, &serde_json::to_vec(&(&digest, ids))?)?;
        if baselines.first().is_none_or(|b| b.digest != digest) {
            baselines.truncate(1);
            baselines.insert(
                0,
                ReviewBaseline {
                    digest: digest.clone(),
                    layers: r
                        .layers
                        .iter()
                        .map(|c| (c.change.clone(), c.version))
                        .collect(),
                },
            );
            atomic(&history, &serde_json::to_vec(&baselines)?)?;
        }
        if since {
            if r.since_review.is_empty() {
                println!(
                    "First review in this workspace. Open the full stack to inspect all layers."
                );
            } else {
                println!("{}", r.since_review);
            }
            println!("{}", html.display());
        } else if json {
            println!(
                "{}",
                serde_json::json!({"since_review":r.since_review,"digest":digest,"combined":r.patch,"notice":r.message,"layers":r.layers})
            );
        } else {
            println!("\n{}", html.display());
        }
    } else {
        let (base, ids): (String, Vec<String>) =
            serde_json::from_slice(&fs::read(receipt).context("review this stack first")?)?;
        let flags = match &args[3..] {
            [flags @ .., flag, expected] if flag == "--expect" => {
                ensure!(
                    expected == &base,
                    "this review was replaced, reopen the stack"
                );
                flags
            }
            flags => flags,
        };
        let paths = match flags {
            [all] if all == "--all" => ids,
            [flag, value] if flag == "--layers" => selection(value, ids.len())?
                .into_iter()
                .map(|i| ids[i - 1].clone())
                .collect(),
            _ => bail!("approve --stack TIP --layers 1,3-5 or --all"),
        };
        let r = remote.call(
            l,
            "reviews/approve-stack",
            Request {
                key,
                base,
                paths,
                ..Default::default()
            },
            &[],
        )?;
        println!("{}", r.message);
    }
    Ok(())
}
fn status(c: &ReviewLayer) -> &'static str {
    if c.carried {
        "Approved · unchanged patch"
    } else if c.approved {
        "Approved"
    } else {
        "Needs review"
    }
}
fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
fn render(
    layers: &[ReviewLayer],
    combined: &str,
    message: &str,
    digest: &str,
    since: &str,
) -> String {
    let mut nav = String::new();
    let mut body = String::new();
    if layers.len() > 1 {
        nav += "<a href='#net'>Combined changes</a>";
        let patch = if !message.is_empty() {
            message
        } else if combined.is_empty() {
            "No net changes"
        } else {
            combined
        };
        body += &format!(
            "<article id='net'><details><summary>Combined changes from stream head</summary><pre>{}</pre></details></article>",
            esc(patch)
        );
    }
    if !since.is_empty() {
        nav += "<a href='#since'>Since my previous review</a>";
        body += &format!(
            "<article id='since'><details><summary>Since my previous review</summary><pre>{}</pre></details></article>",
            esc(since)
        );
    }
    for (i, c) in layers.iter().enumerate() {
        let n = i + 1;
        nav += &format!(
            "<a href='#l{n}'>{n}. {}<small>{} · {} files</small></a>",
            esc(&c.message),
            status(c),
            c.files.len()
        );
        body += &format!(
            "<article id='l{n}'><small>LAYER {n} / {} &nbsp; · &nbsp; {} &nbsp; · &nbsp; v{}</small><h2>{}</h2><p>{} · {} · {}</p>",
            layers.len(),
            status(c),
            c.version,
            esc(&c.message),
            esc(&c.author),
            esc(&c.change),
            esc(&c.revision)
        );
        for e in &c.events {
            if e.action == "comment" {
                body += &format!(
                    "<blockquote><b>{}</b> · {}<br>{}</blockquote>",
                    esc(&e.user),
                    if e.version == c.revision {
                        "This revision"
                    } else {
                        "Earlier revision"
                    },
                    esc(&e.text)
                );
            }
        }
        body += &format!(
            "<details><summary>Approval commands</summary><pre>vcs approve --stack {} --layers {n} --expect {digest}\nvcs approve --stack {} --all --expect {digest}</pre></details>",
            esc(&layers.last().unwrap().change),
            esc(&layers.last().unwrap().change)
        );
        body += "<details open><summary>Changes from parent</summary><pre>";
        for line in c.patch.lines() {
            let class = match line.as_bytes().first() {
                Some(b'+') => "add",
                Some(b'-') => "del",
                _ => "context",
            };
            body += &format!("<span class='{class}'>{}</span>\n", esc(line));
        }
        body += "</pre></details></article>";
    }
    format!(
        r#"<!doctype html><html lang=en><meta charset=utf-8><meta name=viewport content="width=device-width,initial-scale=1"><title>Stack review · Stacksave</title>
<style>
*{{box-sizing:border-box}}body{{margin:auto;max-width:1440px;display:grid;grid-template-columns:280px minmax(0,1fr);background:#101820;color:#edf3fa;font:15px/1.5 system-ui;overflow-wrap:anywhere}}nav,main{{padding:24px}}nav{{position:sticky;top:0;max-height:100vh;overflow:auto}}a,small{{display:block}}a{{padding:12px;color:inherit;text-decoration:none;border-bottom:1px solid #384653}}small,p{{color:#a2bbcf}}article{{margin-bottom:20px;border:1px solid #334555;border-radius:12px;padding:22px;background:#172432}}article:target,a:hover,a:focus{{outline:2px solid #68dfc8;outline-offset:-2px}}summary{{cursor:pointer;color:#68dfc8}}pre{{overflow:auto;background:#101820;padding:14px;font:14px/1.65 monospace}}.add{{color:#97e6a5}}.del{{color:#ffaaa4}}blockquote{{border-left:3px solid #68dfc8;padding-left:14px;margin-left:0}}@media(max-width:760px){{body{{display:block}}nav{{position:static;max-height:40vh}}}}
</style><nav><small>STACKSAVE / REVIEW</small><h1>{} layers</h1>{nav}</nav><main>{body}</main></html>"#,
        layers.len()
    )
}

#[test]
fn ranges() {
    assert_eq!(selection("1,3-5", 5).unwrap(), BTreeSet::from([1, 3, 4, 5]));
    for v in ["", "0", "2-1", "1-3,3", "1-99999999", "2,"] {
        assert!(selection(v, 5).is_err());
    }
}

type Receipts = std::collections::BTreeMap<String, String>;
fn receipts(dir: &Path) -> Result<Receipts> {
    match fs::read(dir.join("reviewed.json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(e) => Err(e.into()),
    }
}
pub(super) fn remember(
    dir: &Path,
    items: impl IntoIterator<Item = (String, String)>,
) -> Result<()> {
    let mut map = receipts(dir)?;
    map.extend(items);
    atomic(&dir.join("reviewed.json"), &serde_json::to_vec(&map)?)
}
pub(super) fn revision(dir: &Path, key: &str) -> Result<String> {
    if let Some(id) = receipts(dir)?.remove(key) {
        return Ok(id);
    }
    fs::read_to_string(dir.join(format!(
        "reviewed-{}",
        vcs_store::digest("review", key.as_bytes())
    )))
    .context("review the current revision first")
}
