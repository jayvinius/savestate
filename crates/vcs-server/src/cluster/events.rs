//! Group only append-only review events. They validate against the same
//! committed submissions and users. Other writes, including stack approvals
//! (which check abandonment), retain their own ordered writer turn.
use super::*;
type ResponseSlot = (oneshot::Sender<Result<Vec<u8>>>, Result<Vec<u8>>);
pub(super) const LIMIT: usize = 32;

pub(crate) fn prepare(s: &mut Server, items: Vec<Item>) -> Result<(Vec<u8>, Vec<ResponseSlot>)> {
    ensure!(!s.preparing && s.pending.is_empty() && items.len() <= LIMIT);
    let mut replies = vec![];
    let mut edits: Vec<Edit> = vec![];
    for item in items {
        ensure!(item.op == "reviews/events" && item.body.len() <= 256 << 10);
        let result = s
            .plan_write(&item.op, &item.body, &item.signature)
            .and_then(|(reply, pending)| {
                ensure!(unframe(&item.body)?.1.is_empty(), "unexpected payload");
                for edit in pending {
                    ensure!(matches!(edit.effect, Effect::Event(..)));
                    if let Some(prior) = edits.iter().find(|e| e.request == edit.request) {
                        ensure!(
                            prior.signature == edit.signature,
                            "idempotency key reused with different content"
                        );
                    } else {
                        edits.push(edit);
                    }
                }
                Ok(reply)
            });
        replies.push((item.reply, result));
    }
    let mut payload = vec![];
    if !edits.is_empty() {
        let meta = encode(&edits)?;
        ensure!(meta.len() <= 60 << 20);
        payload.extend((meta.len() as u32).to_le_bytes());
        payload.extend(meta);
    }
    Ok((payload, replies))
}

pub(super) fn start(
    group: &Arc<Cluster>,
    server: Shared,
    mut rx: tokio::sync::mpsc::Receiver<Item>,
) {
    let weak = Arc::downgrade(group);
    tokio::spawn(async move {
        while let Some(first) = rx.recv().await {
            let Some(g) = weak.upgrade() else { break };
            let _guard = g.writer.lock().await;
            // Close the group before the read barrier. Every request,
            // including one that fails validation, needs a quorum observation
            // after its arrival. No artificial delay for a lone writer.
            let mut items = vec![first];
            while items.len() < LIMIT {
                let Ok(item) = rx.try_recv() else { break };
                items.push(item);
            }
            if !g.is_leader() || !g.barrier().await {
                continue;
            }
            let srv = server.clone();
            let Ok(Ok((payload, replies))) =
                tokio::task::spawn_blocking(move || prepare(&mut srv.lock().unwrap(), items)).await
            else {
                continue;
            };
            if !payload.is_empty() && !g.ask(|ch| Input::Propose(payload, ch)).await {
                continue;
            }
            let s = server.lock().unwrap();
            for (tx, result) in replies {
                let _ = tx.send(result.and_then(|bytes| s.committed_reply(&bytes)));
            }
        }
    });
}
