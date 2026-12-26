//! Answers what comes in through the tunnel.

use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex, PoisonError},
};

use futures_util::FutureExt as _;
use moosicbox_tunnel::{TunnelRequest, TunnelWsRequest};
use moosicbox_ws::WebsocketSender;
use tokio::{sync::mpsc::Receiver, time::timeout};

use crate::{TunnelMessage, sender::TunnelSender};

/// The commands that wait for the one before them, by the client connection
/// they came from. A connection is in here while one of its commands runs.
type Waiting = Arc<Mutex<BTreeMap<u64, VecDeque<TunnelWsRequest>>>>;

impl TunnelSender {
    /// Answers everything that comes in through `messages`, which
    /// [`Self::start`] returned, until the tunnel is closed.
    ///
    /// HTTP requests are answered all at once, by the server on
    /// `service_port` of this machine where the tunnel can't do so itself.
    /// The commands of one WebSocket client run one after the other, in the
    /// order they were sent, while those of other clients go on. They use the
    /// sender `root_sender` returns to reach clients that aren't connected
    /// through the tunnel; without one, a command is dropped.
    pub async fn serve<S, F>(
        &self,
        service_port: u16,
        mut messages: Receiver<TunnelMessage>,
        root_sender: impl Fn() -> F + Clone + Send + Sync + 'static,
    ) where
        S: WebsocketSender + 'static,
        F: Future<Output = Option<S>> + Send,
    {
        let waiting = Waiting::default();

        while let Some(message) = messages.recv().await {
            let text = match message {
                TunnelMessage::Text(text) => text,
                TunnelMessage::Binary(bytes) => {
                    log::warn!(
                        "Ignoring binary message from the tunnel server (size {})",
                        bytes.len()
                    );
                    continue;
                }
                TunnelMessage::Close => {
                    log::info!("Tunnel connection was closed");
                    continue;
                }
                TunnelMessage::Ping(_) | TunnelMessage::Pong(_) | TunnelMessage::Frame(_) => {
                    continue;
                }
            };

            match serde_json::from_str(&text) {
                Ok(TunnelRequest::Http(request)) => {
                    // Added before the next message is read, which may
                    // already abort it
                    let in_flight = self.add_request(&request);
                    let tunnel = self.clone();
                    switchy_async::runtime::Handle::current().spawn_with_name(
                        "tunnel_sender: http request",
                        async move {
                            let request_id = request.request_id;
                            let answer = tunnel.answer_request(service_port, request, &in_flight);
                            if let Err(err) = answer.await {
                                log::error!("Tunnel request {request_id} failed: {err:?}");
                            }
                        },
                    );
                }
                Ok(TunnelRequest::Ws(request)) => {
                    self.queue_ws_request(&waiting, request, &root_sender);
                }
                Ok(TunnelRequest::Abort(request)) => {
                    log::debug!("Aborting request {}", request.request_id);
                    self.abort_request(request.request_id);
                }
                // The connection keeps track of these itself.
                Ok(TunnelRequest::ClientCount(_)) => {}
                Err(err) => {
                    log::error!(
                        "Ignoring message from the tunnel server (size {}): {err}",
                        text.len()
                    );
                }
            }
        }
        log::debug!("Exiting tunnel message loop");
    }

    /// Runs `request` once the earlier ones of its connection are done.
    fn queue_ws_request<S, F>(
        &self,
        waiting: &Waiting,
        request: TunnelWsRequest,
        root_sender: &(impl Fn() -> F + Clone + Send + Sync + 'static),
    ) where
        S: WebsocketSender + 'static,
        F: Future<Output = Option<S>> + Send,
    {
        let conn_id = request.conn_id;
        {
            let mut waiting = waiting.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(queue) = waiting.get_mut(&conn_id) {
                queue.push_back(request);
                return;
            }
            waiting.insert(conn_id, VecDeque::new());
        }

        let tunnel = self.clone();
        let waiting = waiting.clone();
        let root_sender = root_sender.clone();
        switchy_async::runtime::Handle::current().spawn_with_name(
            "tunnel_sender: ws requests",
            async move {
                let mut next = Some(request);
                while let Some(request) = next {
                    let limit = tunnel.timing.command_timeout;
                    let run = tunnel.run_ws_request(request, &root_sender);
                    match timeout(limit, AssertUnwindSafe(run).catch_unwind()).await {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => {
                            log::error!("A ws request from conn_id {conn_id} panicked");
                        }
                        Err(_) => log::error!(
                            "Gave up a ws request from conn_id {conn_id}: it took over {limit:?}"
                        ),
                    }

                    let mut waiting = waiting.lock().unwrap_or_else(PoisonError::into_inner);
                    next = waiting.get_mut(&conn_id).and_then(VecDeque::pop_front);
                    if next.is_none() {
                        waiting.remove(&conn_id);
                    }
                }
            },
        );
    }

    async fn run_ws_request<S, F>(
        &self,
        request: TunnelWsRequest,
        root_sender: &(impl Fn() -> F + Sync),
    ) where
        S: WebsocketSender,
        F: Future<Output = Option<S>> + Send,
    {
        let TunnelWsRequest {
            conn_id,
            request_id,
            body,
            profile,
            ..
        } = request;
        let Some(sender) = root_sender().await else {
            log::error!("Dropping ws request from conn_id {conn_id}: no WebSocket server");
            return;
        };
        if let Err(err) = self
            .ws_request(conn_id, request_id, body, profile, sender)
            .await
        {
            log::error!("Failed to run ws request from conn_id {conn_id}: {err:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::sender::{TunnelSenderHandle, TunnelTiming};

    #[test_log::test(tokio::test)]
    async fn nothing_is_kept_of_a_hundred_thousand_requests() {
        let database = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let (sender, _handle) = TunnelSender::with_target(None, Arc::new(database).into());
        let (messages, received) = tokio::sync::mpsc::channel(64);
        let local = || async { None::<TunnelSenderHandle> };

        let requests = async {
            for request_id in 1..=100_000 {
                let request = json!({
                    "type": "HTTP",
                    "request_id": request_id,
                    "method": "GET",
                    "path": "files/media",
                    "query": {},
                    "payload": null,
                    "headers": null,
                    "encoding": "BINARY",
                    "profile": null,
                });
                let mut texts = vec![request.to_string()];
                if request_id % 3 == 0 {
                    texts.push(json!({"type": "ABORT", "request_id": request_id}).to_string());
                }
                if request_id % 1_000 == 0 {
                    texts.push("neither JSON nor a reason to panic".to_string());
                }
                for text in texts {
                    messages.send(TunnelMessage::Text(text)).await.unwrap();
                }
            }
            drop(messages);
        };
        tokio::join!(sender.serve(1, received, local), requests);

        tokio::time::timeout(Duration::from_secs(10), async {
            while sender.requests_in_flight() > 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(sender.requests_in_flight(), 0);
    }

    #[test_log::test(tokio::test)]
    async fn a_stuck_command_is_given_up() {
        let database = switchy::database_connection::init_sqlite_sqlx(None)
            .await
            .unwrap();
        let (sender, _handle) = TunnelSender::with_target(None, Arc::new(database).into());
        let sender = sender.with_timing(TunnelTiming {
            command_timeout: Duration::from_millis(100),
            ..TunnelTiming::default()
        });
        let (messages, received) = tokio::sync::mpsc::channel(8);
        let (started, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let local = move || {
            let started = started.clone();
            async move {
                started.send(()).unwrap();
                std::future::pending::<Option<TunnelSenderHandle>>().await
            }
        };
        let command = json!({"type": "WS", "conn_id": 1, "request_id": 1, "body": {}});
        for _ in 0..2 {
            let command = TunnelMessage::Text(command.to_string());
            messages.send(command).await.unwrap();
        }
        drop(messages);

        sender.serve(1, received, local).await;

        for _ in 0..2 {
            tokio::time::timeout(Duration::from_secs(10), commands.recv())
                .await
                .expect("the first command holds up the second")
                .unwrap();
        }
    }
}
