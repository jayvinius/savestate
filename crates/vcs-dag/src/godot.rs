//! Only merge property sets when section identities and ordering agree.
//! Multiline values and structural edits require manual reconciliation.
use std::collections::{BTreeMap, BTreeSet};
#[derive(Default)]
struct Section<'a> {
    header: &'a str,
    order: Vec<&'a str>,
    props: BTreeMap<&'a str, &'a str>,
}
fn sections(text: &str) -> Option<Vec<Section<'_>>> {
    let mut result = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            result.push(Section {
                header: line,
                ..Default::default()
            });
            continue;
        }
        let section = result.last_mut()?;
        let (key, value) = line.split_once(" = ")?;
        if key.is_empty()
            || key.contains(' ')
            || value.ends_with(['[', '{', ',', '('])
            || value.matches('"').count() % 2 != 0
        {
            return None;
        }
        if section.props.insert(key, value).is_some() {
            return None;
        }
        section.order.push(key);
    }
    if !result.first()?.header.starts_with("[gd_") {
        return None;
    }
    Some(result)
}
pub fn merge(base: &str, ours: &str, theirs: &str) -> Option<String> {
    let (a, b, c) = (sections(base)?, sections(ours)?, sections(theirs)?);
    if a.len() != b.len() || a.len() != c.len() {
        return None;
    }
    let mut out = String::new();
    for ((x, y), z) in a.iter().zip(&b).zip(&c) {
        if x.header != y.header || x.header != z.header {
            return None;
        }
        if !out.is_empty() {
            out.push('\n')
        }
        out.push_str(x.header);
        out.push('\n');
        let mut seen = BTreeSet::new();
        for key in x.order.iter().chain(&y.order).chain(&z.order) {
            if !seen.insert(key) {
                continue;
            }
            let (base, ours, theirs) = (x.props.get(key), y.props.get(key), z.props.get(key));
            let value = if ours == base {
                theirs
            } else if theirs == base || ours == theirs {
                ours
            } else {
                return None;
            };
            if let Some(value) = value {
                out.push_str(&format!("{key} = {value}\n"))
            }
        }
    }
    Some(out)
}
#[test]
fn independent_properties() {
    let a = "[gd_scene format=3]\n[node name=\"Ship\"]\nx = 1\ny = 2\n";
    let b = a.replace("x = 1", "x = 3");
    assert!(
        merge(a, &b, &a.replace("y = 2", "y = 4"))
            .unwrap()
            .ends_with("x = 3\ny = 4\n")
    );
    assert!(merge(a, &b, &a.replace("x = 1", "x = 4")).is_none());
    assert!(merge(a, &b, &a.replace("Ship", "Other")).is_none());
}
