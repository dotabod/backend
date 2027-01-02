//! A Socket.IO client for the Steam, Twitch chat and Twitch events services.
//!
//! Reconnects forever. Messages sent while disconnected wait for the connection, as in the
//! JavaScript client.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};
use tokio_tungstenite::{connect_async_with_config, MaybeTlsStream, WebSocketStream};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const RETRY_AFTER: Duration = Duration::from_secs(1);
const RETRY_AT_MOST: Duration = Duration::from_secs(5);

type Connection = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Debug, PartialEq)]
pub enum Incoming {
    Connected,
    Disconnected,
    Event { name: String, args: Vec<Value> },
}

#[derive(Debug, PartialEq)]
pub enum RequestError {
    /// No answer in time, which includes a service that is not connected.
    TimedOut,
    /// The service answered with an error.
    Refused(String),
}

impl fmt::Display for RequestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TimedOut => formatter.write_str("timed out"),
            Self::Refused(reason) => formatter.write_str(reason),
        }
    }
}

impl std::error::Error for RequestError {}

struct Outgoing {
    /// The event name followed by its arguments.
    content: Vec<Value>,
    answer: Option<oneshot::Sender<Vec<Value>>>,
}

#[derive(Clone)]
pub struct SocketClient {
    connected: Arc<AtomicBool>,
    outbox: mpsc::UnboundedSender<Outgoing>,
}

impl SocketClient {
    /// `address` looks like `ws://steam:5035`.
    pub fn connect(address: &str) -> (Self, mpsc::UnboundedReceiver<Incoming>) {
        let (outbox, waiting) = mpsc::unbounded_channel();
        let (events, incoming) = mpsc::unbounded_channel();
        let connected = Arc::new(AtomicBool::new(false));
        let runner = Runner {
            address: format!("{address}/socket.io/?EIO=4&transport=websocket"),
            connected: Arc::clone(&connected),
            events,
            waiting,
        };
        tokio::spawn(runner.run());
        (Self { connected, outbox }, incoming)
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub fn emit(&self, name: &str, args: impl IntoIterator<Item = Value>) {
        self.send(name, args, None);
    }

    /// Asks a service that answers with `(error, result)`.
    pub async fn request(
        &self,
        name: &str,
        args: impl IntoIterator<Item = Value>,
        within: Duration,
    ) -> Result<Value, RequestError> {
        let mut answer = self.ask(name, args, within).await?.into_iter();
        match answer.next().unwrap_or_default() {
            Value::Null => Ok(answer.next().unwrap_or_default()),
            Value::String(reason) => Err(RequestError::Refused(reason)),
            other => Err(RequestError::Refused(other.to_string())),
        }
    }

    /// Returns everything the service answers with, without looking for an error.
    pub async fn ask(
        &self,
        name: &str,
        args: impl IntoIterator<Item = Value>,
        within: Duration,
    ) -> Result<Vec<Value>, RequestError> {
        let (answer, receive) = oneshot::channel();
        self.send(name, args, Some(answer));
        match timeout(within, receive).await {
            Ok(Ok(answer)) => Ok(answer),
            _ => Err(RequestError::TimedOut),
        }
    }

    fn send(
        &self,
        name: &str,
        args: impl IntoIterator<Item = Value>,
        answer: Option<oneshot::Sender<Vec<Value>>>,
    ) {
        let content = std::iter::once(Value::from(name)).chain(args).collect();
        // The runner only stops once every client is gone.
        let _ = self.outbox.send(Outgoing { content, answer });
    }
}

struct Runner {
    address: String,
    connected: Arc<AtomicBool>,
    events: mpsc::UnboundedSender<Incoming>,
    waiting: mpsc::UnboundedReceiver<Outgoing>,
}

enum Ended {
    /// Nobody can send anything anymore.
    Unused,
    Lost,
}

impl From<SocketError> for Ended {
    fn from(_: SocketError) -> Self {
        Self::Lost
    }
}

impl Runner {
    async fn run(mut self) {
        let mut retry_after = RETRY_AFTER;
        loop {
            let ended = self.session().await;
            if self.connected.swap(false, Ordering::Relaxed) {
                retry_after = RETRY_AFTER;
                let _ = self.events.send(Incoming::Disconnected);
            }
            if matches!(ended, Err(Ended::Unused)) {
                return;
            }
            sleep(retry_after).await;
            retry_after = (retry_after * 2).min(RETRY_AT_MOST);
        }
    }

    async fn session(&mut self) -> Result<(), Ended> {
        let opening = timeout(CONNECT_TIMEOUT, open(&self.address)).await;
        let (mut socket, silence) = opening.map_err(|_| Ended::Lost)??;
        self.connected.store(true, Ordering::Relaxed);
        let _ = self.events.send(Incoming::Connected);

        let mut answers = HashMap::new();
        let mut last_id = 0_u64;
        loop {
            tokio::select! {
                message = timeout(silence, socket.next()) => {
                    // The server pings, so silence means the connection is dead.
                    let Ok(Some(message)) = message else { return Err(Ended::Lost) };
                    if let Message::Text(text) = message? {
                        self.receive(&text, &mut socket, &mut answers).await?;
                    }
                }
                outgoing = self.waiting.recv() => {
                    let Outgoing { content, answer } = outgoing.ok_or(Ended::Unused)?;
                    let content = Value::Array(content);
                    let packet = match answer {
                        None => format!("42{content}"),
                        // Given up while it waited for the connection.
                        Some(answer) if answer.is_closed() => continue,
                        Some(answer) => {
                            answers.retain(|_, other: &mut oneshot::Sender<_>| !other.is_closed());
                            last_id += 1;
                            answers.insert(last_id, answer);
                            format!("42{last_id}{content}")
                        }
                    };
                    socket.send(Message::text(packet)).await?;
                }
            }
        }
    }

    async fn receive(
        &self,
        text: &str,
        socket: &mut Connection,
        answers: &mut HashMap<u64, oneshot::Sender<Vec<Value>>>,
    ) -> Result<(), Ended> {
        if text == "2" {
            socket.send(Message::text("3")).await?;
        } else if let Some(event) = text.strip_prefix("42") {
            if let Some((_, mut args)) = split_id(event).filter(|(_, args)| !args.is_empty()) {
                if let Value::String(name) = args.remove(0) {
                    let _ = self.events.send(Incoming::Event { name, args });
                }
            }
        } else if let Some(answer) = text.strip_prefix("43").or_else(|| without_bytes(text)) {
            if let Some((Some(id), args)) = split_id(answer) {
                if let Some(waiting) = answers.remove(&id) {
                    let _ = waiting.send(args);
                }
            }
        } else if text.starts_with("41") || text.starts_with('1') {
            return Err(Ended::Lost);
        }
        Ok(())
    }
}

/// Connects and joins the default namespace. Also returns how long the server may stay silent.
async fn open(address: &str) -> Result<(Connection, Duration), Ended> {
    // Small messages go out at once, as in Node.
    let (mut socket, _) = connect_async_with_config(address, None, true).await?;
    let mut silence = Duration::MAX;
    while let Some(message) = socket.next().await {
        let Message::Text(text) = message? else { continue };
        if let Some(settings) = text.strip_prefix('0') {
            let settings: Value = serde_json::from_str(settings).map_err(|_| Ended::Lost)?;
            let millis = |key: &str| settings[key].as_u64().ok_or(Ended::Lost);
            silence = Duration::from_millis(millis("pingInterval")? + millis("pingTimeout")?);
            socket.send(Message::text("40")).await?;
        } else if text.starts_with("40") {
            return Ok((socket, silence));
        } else if text.as_str() == "2" {
            socket.send(Message::text("3")).await?;
        } else {
            break;
        }
    }
    Err(Ended::Lost)
}

/// Bytes in an answer follow in messages of their own. Nobody reads them, so a placeholder stays
/// where they belong. The answer starts with their number, as in `461-12[null]`.
fn without_bytes(text: &str) -> Option<&str> {
    Some(text.strip_prefix("46")?.split_once('-')?.1)
}

/// Splits `12["name",1]` into the ID and the content.
fn split_id(text: &str) -> Option<(Option<u64>, Vec<Value>)> {
    let start = text.find('[')?;
    let id = match &text[..start] {
        "" => None,
        id => Some(id.parse().ok()?),
    };
    Some((id, serde_json::from_str(&text[start..]).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn splits_the_id_from_the_content() {
        assert_eq!(split_id(r#"["a",1]"#), Some((None, vec![json!("a"), json!(1)])));
        assert_eq!(split_id("12[]"), Some((Some(12), vec![])));
        assert_eq!(split_id("/other,1[]"), None);
        assert_eq!(split_id("12"), None);
    }
}
