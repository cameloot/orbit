//! Bound outstanding receive tasks even when completed QUIC streams are
//! arriving faster than the downstream decoder or relay can consume them.

use std::future::Future;

use tokio::task::JoinSet;

/// QUIC already bounds open streams; this also bounds tasks holding fully
/// received payloads while waiting on a full application channel.
const MAX_RECEIVERS: usize = 32;

pub(crate) async fn receive_video_streams<F, Fut>(conn: quinn::Connection, receive: F)
where
    F: Fn(quinn::RecvStream) -> Fut + Send,
    Fut: Future<Output = ()> + Send + 'static,
{
    let mut active = JoinSet::new();
    loop {
        tokio::select! {
            _ = conn.closed() => break,
            _ = active.join_next(), if !active.is_empty() => {}
            stream = conn.accept_uni(), if active.len() < MAX_RECEIVERS => {
                let Ok(stream) = stream else { break };
                let _ = active.spawn(receive(stream));
            }
        }
    }
    // Dropping the set aborts all pending reads and channel sends.
}
