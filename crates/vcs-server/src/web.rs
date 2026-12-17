//! One-use read-only review pages. Mutations require signed CLI requests.
use super::*;
fn escape(t: &str) -> String {
    t.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
pub async fn reviews(
    axum::Extension(group): axum::Extension<cluster::Group>,
    State(server): State<Shared>,
    Route(token): Route<String>,
) -> Response {
    if let Some(g) = group
        && !g.barrier().await
    {
        return cluster::unavailable();
    }
    let mut s = server.lock().unwrap();
    let Some((who, expires)) = s.tickets.remove(&token) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if expires < now() || !s.state.users.contains_key(&who) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut html = String::from(
        r#"<!doctype html><html lang="en"><meta charset=utf-8><meta name=viewport content="width=device-width,initial-scale=1"><title>Stacksave · Review queue</title>
<style>body{font:16px system-ui;background:#101821;color:#ecf4fa;max-width:860px;margin:5vh auto;padding:0 20px}h1{font-size:38px}article{border:1px solid #344253;background:#162230;border-radius:12px;margin:24px 0;padding:24px;overflow-wrap:anywhere}summary{cursor:pointer;color:#66ddc0}code,small{color:#98bacc}li,p{line-height:1.6}small{letter-spacing:1px}</style><small>STACKSAVE / STUDIO</small><h1>Review queue</h1>"#,
    );
    let h = &s.state;
    let mut revisions = std::collections::HashMap::new();
    let mut landed = BTreeSet::new();
    for c in std::iter::once(&h.main).chain(&h.history).chain(
        h.streams
            .values()
            .flat_map(|s| std::iter::once(&s.head).chain(&s.history)),
    ) {
        if let Ok(id) = c.id() {
            landed.insert(id.clone());
            revisions.insert(id, c);
        }
    }
    for c in h.reviews.values().flatten() {
        if let Ok(id) = c.id() {
            revisions.insert(id, c);
        }
    }
    let approvals = h.approvals();
    for (key, versions) in &h.reviews {
        let Some(c) = versions.last() else { continue };
        if c.id().is_ok_and(|id| landed.contains(&id)) {
            continue;
        }
        let status = match approvals.status(c) {
            Ok(ApprovalStatus::Current) => "Approved",
            Ok(ApprovalStatus::Carried) => "Approved · unchanged patch",
            _ => "Needs review",
        };
        html.push_str(&format!(
            "<article><small>{status} · v{}</small><h2>{}</h2><code>{}</code>",
            versions.len(),
            escape(&c.message),
            escape(key)
        ));
        if let Some(base) = revisions.get(&c.parent) {
            let paths = changes(&base.tree, &c.tree);
            html.push_str(&format!(
                "<details open><summary>{} changed files</summary><ul>",
                paths.len()
            ));
            for k in paths {
                let size = c
                    .tree
                    .lookup(&k)
                    .ok()
                    .flatten()
                    .map(|b| format!("{} bytes", b.size()))
                    .unwrap_or("deleted".into());
                html.push_str(&format!("<li>{} <small>{size}</small></li>", escape(&k)))
            }
            html.push_str("</ul></details>");
        }
        let revision = c.id().ok();
        if let Some(events) = h.events.get(key) {
            for e in events {
                html.push_str(&format!(
                    "<p><strong>{}</strong> · {} · {} {}</p>",
                    escape(&e.user),
                    escape(&e.action),
                    if revision.as_ref() == Some(&e.version) {
                        "current"
                    } else {
                        "earlier revision"
                    },
                    escape(&crate::anchors::display(&s.store, c, e))
                ))
            }
        }
        html.push_str("</article>");
    }
    ([("content-type","text/html; charset=utf-8"),("content-security-policy","sandbox; default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"),("cache-control","no-store"),("referrer-policy","no-referrer"),("x-content-type-options","nosniff")],html).into_response()
}
