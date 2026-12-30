//! Finds a connection manager of Steam and exchanges messages with it.

use std::collections::VecDeque;
use std::io::Read;
use std::time::Duration;

use flate2::read::GzDecoder;
use futures_util::{SinkExt, StreamExt};
use prost::bytes::{Buf, Bytes};
use prost::Message;
use tokio::net::TcpStream;
use tokio::time::{timeout, timeout_at, Instant};
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::{connect_async_with_config, MaybeTlsStream, WebSocketStream};

use crate::proto::{emsg, Header, Multi, NO_JOB};

/// Set in the message type if the message is a protobuf, which all of ours are.
pub const PROTOBUF: u32 = 0x8000_0000;

const DIRECTORY_TIMEOUT: Duration = Duration::from_secs(5);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const PING_AFTER: Duration = Duration::from_secs(30);
const UNANSWERED_PINGS: u32 = 3;
const LARGEST_BATCH: u64 = 64 * 1024 * 1024;

/// The connection is closed or no longer makes sense.
#[derive(Debug)]
pub struct Lost;

/// Fetches the addresses of the connection managers, the least busy first.
pub async fn servers(
    http: &reqwest::Client,
    api: &str,
    cell_id: u32,
) -> Result<Vec<String>, String> {
    let address = format!("{api}/ISteamDirectory/GetCMListForConnect/v0001/");
    let cell_id = cell_id.to_string();
    let query = [("format", "vdf"), ("cellid", cell_id.as_str()), ("cmtype", "websockets")];
    let request = http.get(address).query(&query).timeout(DIRECTORY_TIMEOUT);
    let response = request.send().await.map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP error {}", response.status().as_u16()));
    }
    Ok(parse_servers(&response.text().await.map_err(|error| error.to_string())?))
}

/// Reads the text format that Steam uses for its own client.
fn parse_servers(text: &str) -> Vec<String> {
    let mut servers = Vec::new();
    let (mut endpoint, mut load, mut usable) = (None, f64::MAX, true);
    let mut strings = Vec::new();
    // Every second part is inside quotes. No value we need contains one.
    for (index, part) in text.split('"').enumerate() {
        if index % 2 == 1 {
            strings.push(part);
            if let [key, value] = strings[..] {
                match key {
                    "endpoint" => endpoint = Some(value.to_owned()),
                    "wtd_load" => load = value.parse().unwrap_or(f64::MAX),
                    "type" => usable &= value == "websockets",
                    "realm" => usable &= value == "steamglobal",
                    _ => {}
                }
                strings.clear();
            }
        } else if part.contains(['{', '}']) {
            strings.clear();
            if let Some(endpoint) = endpoint.take().filter(|_| usable) {
                servers.push((load, endpoint));
            }
            (load, usable) = (f64::MAX, true);
        }
    }
    servers.sort_by(|(one, _), (other, _)| one.total_cmp(other));
    servers.into_iter().map(|(_, endpoint)| endpoint).collect()
}

pub struct Packet {
    pub kind: u32,
    pub header: Header,
    pub body: Bytes,
}

pub struct Connection {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    waiting: VecDeque<Packet>,
    quiet_until: Instant,
    unanswered_pings: u32,
    last_job: u64,
    pub steam_id: u64,
    pub session_id: i32,
}

impl Connection {
    pub async fn open(address: &str) -> Result<Self, Lost> {
        // Small messages go out at once, as in Node.
        let opened = connect_async_with_config(address, None, true).await;
        let (socket, _) = opened.map_err(|_| Lost)?;
        Ok(Self {
            socket,
            waiting: VecDeque::new(),
            quiet_until: Instant::now() + PING_AFTER,
            unanswered_pings: 0,
            last_job: 0,
            steam_id: 0,
            session_id: 0,
        })
    }

    pub async fn send(&mut self, kind: u32, body: &impl Message) -> Result<(), Lost> {
        self.send_with(kind, Header::default(), body).await
    }

    /// Fills in who sends the message.
    pub async fn send_with(
        &mut self,
        kind: u32,
        header: Header,
        body: &impl Message,
    ) -> Result<(), Lost> {
        let anonymous = matches!(kind, emsg::HELLO | emsg::SERVICE_METHOD_CALL_NON_AUTHED);
        let header = Header {
            steam_id: Some(if anonymous { 0 } else { self.steam_id }),
            session_id: Some(if anonymous { 0 } else { self.session_id }),
            source_job: header.source_job.or(Some(NO_JOB)),
            target_job: Some(NO_JOB),
            ..header
        };
        let packet = encode(kind, &header, &body.encode_to_vec());
        self.send_frame(Frame::binary(packet)).await
    }

    /// Gives up on a connection that is stuck, because nothing is read in the meantime.
    async fn send_frame(&mut self, frame: Frame) -> Result<(), Lost> {
        timeout(SEND_TIMEOUT, self.socket.send(frame)).await.map_err(|_| Lost)?.map_err(|_| Lost)
    }

    /// Calls a method such as `Authentication.PollAuthSessionStatus#1`. The answer is a
    /// `SERVICE_METHOD_RESPONSE` for the returned job.
    pub async fn call(
        &mut self,
        kind: u32,
        method: &str,
        body: &impl Message,
    ) -> Result<u64, Lost> {
        self.last_job += 1;
        let header = Header {
            source_job: Some(self.last_job),
            target_job_name: Some(method.to_owned()),
            realm: Some(1),
            ..Header::default()
        };
        self.send_with(kind, header, body).await?;
        Ok(self.last_job)
    }

    pub async fn close(&mut self) -> Result<(), Lost> {
        self.socket.close(None).await.map_err(|_| Lost)
    }

    /// Can be cancelled without losing a message.
    pub async fn next(&mut self) -> Result<Packet, Lost> {
        loop {
            if let Some(packet) = self.waiting.pop_front() {
                let Header { steam_id, session_id, .. } = packet.header;
                if let (Some(steam_id @ 1..), Some(session_id)) = (steam_id, session_id) {
                    if session_id != 0 {
                        (self.steam_id, self.session_id) = (steam_id, session_id);
                    }
                }
                return Ok(packet);
            }
            let Ok(frame) = timeout_at(self.quiet_until, self.socket.next()).await else {
                if self.unanswered_pings == UNANSWERED_PINGS {
                    return Err(Lost);
                }
                self.unanswered_pings += 1;
                self.quiet_until = Instant::now() + PING_AFTER;
                self.send_frame(Frame::Ping(Bytes::new())).await?;
                continue;
            };
            self.unanswered_pings = 0;
            self.quiet_until = Instant::now() + PING_AFTER;
            match frame {
                Some(Ok(Frame::Binary(frame))) => unpack(frame, &mut self.waiting)?,
                Some(Ok(Frame::Close(_)) | Err(_)) | None => return Err(Lost),
                Some(Ok(_)) => {}
            }
        }
    }
}

/// Also the layout of messages to and from the Game Coordinator.
pub fn encode(kind: u32, header: &Header, body: &[u8]) -> Vec<u8> {
    let length = header.encoded_len();
    let mut packet = Vec::with_capacity(8 + length + body.len());
    packet.extend((kind | PROTOBUF).to_le_bytes());
    packet.extend((length as u32).to_le_bytes());
    header.encode_raw(&mut packet);
    packet.extend(body);
    packet
}

/// Returns `None` for the few messages that are not protobufs, and for broken ones.
pub fn decode(mut packet: Bytes) -> Option<Packet> {
    let kind = packet.try_get_u32_le().ok().filter(|kind| kind & PROTOBUF != 0)?;
    let length = packet.try_get_u32_le().ok()? as usize;
    if length > packet.len() {
        return None;
    }
    let header = Header::decode(packet.split_to(length)).ok()?;
    Some(Packet { kind: kind & !PROTOBUF, header, body: packet })
}

/// Takes batches apart, which can hold further batches.
fn unpack(frame: Bytes, packets: &mut VecDeque<Packet>) -> Result<(), Lost> {
    let Some(packet) = decode(frame) else { return Ok(()) };
    if packet.kind != emsg::MULTI {
        packets.push_back(packet);
        return Ok(());
    }
    let batch = Multi::decode(packet.body).map_err(|_| Lost)?;
    let mut messages = batch.body.unwrap_or_default();
    if batch.size_unzipped.is_some_and(|size| size > 0) {
        let mut unzipped = Vec::new();
        let mut reader = GzDecoder::new(&messages[..]).take(LARGEST_BATCH);
        reader.read_to_end(&mut unzipped).map_err(|_| Lost)?;
        messages = unzipped.into();
    }
    while !messages.is_empty() {
        let length = messages.try_get_u32_le().map_err(|_| Lost)? as usize;
        if length > messages.len() {
            return Err(Lost);
        }
        unpack(messages.split_to(length), packets)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{GcEnvelope, LoggedOff};
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// The bytes are from steam-user 5.3.0, as in `steam-schemas.test.ts`.
    #[test]
    fn matches_the_bytes_of_the_node_library() {
        let header = Header {
            steam_id: Some(76_561_198_000_000_001),
            target_job: Some(18_446_744_073_709_551_614),
            ..Header::default()
        };
        assert_eq!(hex(&header.encode_to_vec()), "09014c5e020100100159feffffffffffffff");
        let payload = Some(Bytes::from_static(&[1, 2, 3]));
        let envelope = GcEnvelope { app_id: Some(570), kind: Some(4006 | PROTOBUF), payload };
        assert_eq!(hex(&envelope.encode_to_vec()), "08ba0410a69f8080081a03010203");
    }

    #[test]
    fn picks_the_least_busy_websocket_servers() {
        let server = |endpoint: &str, kind: &str, realm: &str, load: &str| {
            format!(
                "\"0\"\n{{\n\"endpoint\"\t\"{endpoint}\"\n\"type\"\t\"{kind}\"\n\"dc\"\t\"\"\n\
                 \"realm\"\t\"{realm}\"\n\"wtd_load\"\t\"{load}\"\n}}\n"
            )
        };
        let list = [
            server("busy:443", "websockets", "steamglobal", "90.5"),
            server("tcp:27017", "netfilter", "steamglobal", "1"),
            server("china:443", "websockets", "steamchina", "1"),
            server("idle:27018", "websockets", "steamglobal", "9.25"),
        ];
        let list = list.concat();
        let text =
            format!("\"response\"\n{{\n\"serverlist\"\n{{\n{list}}}\n\"success\"\t\"1\"\n}}");
        assert_eq!(parse_servers(&text), ["idle:27018", "busy:443"]);
        assert!(parse_servers("<html>oops</html>").is_empty());
    }

    fn logged_off(result: i32) -> Vec<u8> {
        let body = LoggedOff { result: Some(result) }.encode_to_vec();
        encode(emsg::LOGGED_OFF, &Header::default(), &body)
    }

    fn batch(messages: &[Vec<u8>], zip: bool) -> Vec<u8> {
        let mut body = Vec::new();
        for message in messages {
            body.extend((message.len() as u32).to_le_bytes());
            body.extend(message);
        }
        let size_unzipped = zip.then_some(body.len() as u32);
        if zip {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(&body).unwrap();
            body = encoder.finish().unwrap();
        }
        let multi = Multi { size_unzipped, body: Some(body.into()) };
        encode(emsg::MULTI, &Header::default(), &multi.encode_to_vec())
    }

    #[test]
    fn takes_nested_batches_apart_in_order() {
        let inner = batch(&[logged_off(2), logged_off(3)], true);
        let outer = batch(&[logged_off(1), inner, logged_off(4)], false);
        let mut packets = VecDeque::new();
        unpack(outer.into(), &mut packets).unwrap();
        let results: Vec<_> = packets
            .into_iter()
            .map(|packet| LoggedOff::decode(packet.body).unwrap().result())
            .collect();
        assert_eq!(results, [1, 2, 3, 4]);
    }

    #[test]
    fn gives_up_on_a_broken_batch() {
        let broken = Multi { size_unzipped: Some(9), body: Some(Bytes::from_static(b"not gzip")) };
        let cut_off = Multi { size_unzipped: None, body: Some(Bytes::from_static(&[9, 0, 0, 0])) };
        for multi in [broken, cut_off] {
            let frame = encode(emsg::MULTI, &Header::default(), &multi.encode_to_vec());
            assert!(unpack(frame.into(), &mut VecDeque::new()).is_err());
        }
        // Neither a protobuf nor long enough.
        assert!(decode(Bytes::from_static(&[1, 0, 0, 0, 9, 9, 9, 9])).is_none());
        assert!(decode(Bytes::from_static(&[1, 0, 0, 128, 9, 0, 0, 0])).is_none());
    }
}
