//! Journal tip edits without serializing every previous undo view on each keypress.
//! A checkpoint or any general workspace operation returns to a full snapshot.
use super::*;

#[derive(Serialize, Deserialize)]
struct TipEdit {
    at: usize,
    device: Id,
    op: Operation,
    // Replacement at the old cursor, optionally followed by one new child.
    patches: Vec<(Commit, Vec<String>)>,
}
impl Local {
    pub fn load(store: &Store) -> Result<Self> {
        store.replay(|l: &mut Self, bytes| {
            let edit: TipEdit = vcs_store::decode(bytes)?;
            ensure!(
                edit.at == l.view.at
                    && edit.at + 1 == l.view.stack.len()
                    && (1..=2).contains(&edit.patches.len()),
                "invalid tip edit"
            );
            let old = l.view.clone();
            let mut tree = old.current().tree.clone();
            l.view.stack.pop();
            for (mut patch, removed) in edit.patches {
                tree = tree.patched(&patch.tree, &removed)?;
                patch.tree = tree.clone();
                l.view.stack.push(patch);
            }
            l.view.at = l.view.stack.len() - 1;
            l.device = edit.device;
            l.pending.selective |= !l.pending.groups.is_empty();
            l.push_operation(edit.op, old)
        })
    }
    pub fn save_tip(&self, store: &mut Store) -> Result<()> {
        let previous = &self.undo.last().context("missing undo view")?.1;
        ensure!(
            previous.at + 1 == previous.stack.len() && self.view.at + 1 == self.view.stack.len()
        );
        let mut prev = &previous.current().tree;
        let mut patches = vec![];
        for c in &self.view.stack[previous.at..] {
            let mut patch = c.clone();
            patch.tree = Tree::new();
            let mut removed = vec![];
            for k in changes(prev, &c.tree) {
                if let Some(blob) = c.tree.lookup(&k)? {
                    patch.tree.insert(k, blob.clone());
                } else {
                    removed.push(k);
                }
            }
            patches.push((patch, removed));
            prev = &c.tree;
        }
        // Avoid replaying a bulk import on every subsequent CLI invocation.
        if patches.iter().any(|(patch, _)| patch.tree.len() >= 1024) {
            return store.commit(self);
        }
        let data = encode(&TipEdit {
            at: previous.at,
            device: self.device.clone(),
            op: self.ops.last().context("missing operation")?.clone(),
            patches,
        })?;
        if data.len() > 8 << 20 || store.delta_count() >= 128 {
            store.commit(self)
        } else {
            store.commit_delta(&data)
        }
    }
}
