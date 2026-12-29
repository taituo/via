//! A Chrome DevTools Protocol connection over any byte stream.
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

pub struct Cdp {
    tx: mpsc::UnboundedSender<Message>,
    pending: Pending,
    next: AtomicU64,
    dead: Arc<AtomicBool>,
}

pub fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Cdp {
    /// `path` is the browser's own `/devtools/browser/...` path. Events arrive on the receiver.
    pub async fn connect(
        io: Box<dyn Stream>,
        path: &str,
    ) -> Result<(Arc<Cdp>, mpsc::UnboundedReceiver<Value>), String> {
        // Chrome answers only requests whose Host is an IP address or localhost.
        let url = format!("ws://127.0.0.1{path}");
        let cfg = WebSocketConfig::default().max_message_size(None).max_frame_size(None);
        let (ws, _) = tokio_tungstenite::client_async_with_config(url, io, Some(cfg))
            .await
            .map_err(|e| format!("browser refused the connection: {e}"))?;
        let (mut sink, mut source) = ws.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let pending: Pending = Arc::default();
        let dead = Arc::new(AtomicBool::new(false));
        tokio::spawn(async move {
            while let Some(m) = rx.recv().await {
                if sink.send(m).await.is_err() {
                    break;
                }
            }
        });
        let (p, d) = (pending.clone(), dead.clone());
        tokio::spawn(async move {
            while let Some(Ok(m)) = source.next().await {
                let Message::Text(t) = m else { continue };
                let Ok(mut v) = serde_json::from_str::<Value>(&t) else { continue };
                if let Some(id) = v["id"].as_u64() {
                    let Some(reply) = lock(&p).remove(&id) else { continue };
                    let r = match v["error"]["message"].as_str() {
                        Some(e) => Err(e.to_string()),
                        None => Ok(v["result"].take()),
                    };
                    let _ = reply.send(r);
                } else {
                    let _ = ev_tx.send(v);
                }
            }
            d.store(true, Ordering::SeqCst);
            lock(&p).clear(); // drops the senders, so every waiting call fails
        });
        Ok((Arc::new(Cdp { tx, pending, next: AtomicU64::new(1), dead }), ev_rx))
    }

    pub fn alive(&self) -> bool {
        !self.dead.load(Ordering::SeqCst)
    }

    /// Calls `method`, in a tab's session or, with an empty `session`, on the browser.
    pub async fn call(&self, session: &str, method: &str, params: Value) -> Result<Value, String> {
        const GONE: &str = "lost the browser";
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut m = json!({"id": id, "method": method, "params": params});
        if !session.is_empty() {
            m["sessionId"] = json!(session);
        }
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        if !self.alive() || self.tx.send(Message::text(m.to_string())).is_err() {
            lock(&self.pending).remove(&id);
            return Err(GONE.into());
        }
        match tokio::time::timeout(Duration::from_secs(20), rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(GONE.into()),
            Err(_) => {
                lock(&self.pending).remove(&id);
                Err(format!("{method} got no answer in 20 s"))
            }
        }
    }
}
