//! Plays Steam: the server list and the web API over HTTP, and a connection manager with the
//! Game Coordinator behind it.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use aws_lc_rs::encoding::{AsDer, PublicKeyX509Der};
use aws_lc_rs::rsa::{KeySize, Pkcs1PrivateDecryptingKey, PrivateDecryptingKey};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::Router;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use dotabod_steam::proto::{
    emsg, gcmsg, AccessTokenResponse, BeginAuthRequest, BeginAuthResponse, Confirmation,
    FindSourceTvGames, GcEnvelope, GuardCodeRequest, Header, LogOnResponse, Multi, Persona,
    PersonaState, PollAuthResponse, RequestFriendData, RsaKeyResponse, SourceTvGames,
};
use flate2::write::GzEncoder;
use flate2::Compression;
use futures_util::{SinkExt, StreamExt};
use prost::Message;
use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout, Instant};
use tokio_tungstenite::tungstenite::Message as Frame;

use crate::node;

pub const BOT: u64 = 76_561_198_000_000_001;
pub const DOTA: u32 = 570;
const PROTOBUF: u32 = 0x8000_0000;
const WRONG_CODE: i32 = 88;

/// A message from the service.
pub struct Received {
    pub at: Instant,
    pub connection: usize,
    /// The method, the number of a coordinator message as in `gc 4006`, or else the number.
    pub name: String,
    pub header: Vec<u8>,
    pub body: Vec<u8>,
}

pub enum Order {
    Send(Vec<u8>),
    Close,
    Freeze,
}

#[derive(Default)]
pub struct World {
    pub received: Vec<Received>,
    pub connections: usize,
    pub open: usize,
    pub most_open: usize,
    pub current: Option<mpsc::UnboundedSender<Order>>,

    /// The results of the next logons, where zero stands for no answer. Later ones work.
    pub logons: VecDeque<i32>,
    pub asks_for_code: bool,
    pub polls: usize,
    /// As the service sent them, but decrypted.
    pub passwords: Vec<String>,
    pub key: Option<Pkcs1PrivateDecryptingKey>,

    pub coordinator_away: bool,
    /// What the coordinator answers by the type of the request.
    pub answers: HashMap<u32, Vec<u8>>,
    pub source_tv: Option<fn(u32) -> SourceTvGames>,

    /// How many of the next requests for the server list fail.
    pub broken_lists: usize,
    pub list: String,
    /// The answers of the web API by the name of the method. The last one stays.
    pub web: HashMap<&'static str, VecDeque<(u16, Value)>>,
    pub requests: Vec<String>,
}

pub type Shared = Arc<Mutex<World>>;

pub fn look(world: &Shared) -> MutexGuard<'_, World> {
    world.lock().unwrap()
}

/// Waits for something that happens in the background.
pub async fn until(world: &Shared, what: &str, is_done: impl Fn(&World) -> bool) {
    let done = async {
        while !is_done(&look(world)) {
            sleep(Duration::from_millis(5)).await;
        }
    };
    if timeout(Duration::from_secs(400), done).await.is_err() {
        let world = look(world);
        let names: Vec<_> = world.received.iter().map(|one| one.name.as_str()).collect();
        panic!("{what} did not happen. Received: {names:?}");
    }
}

/// Starts the servers. Returns the address for `STEAM_API_URL`.
pub async fn start(world: &Shared) -> String {
    let manager = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let web = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", web.local_addr().unwrap());
    let endpoint = manager.local_addr().unwrap();
    look(world).list = format!(
        "\"response\"\n{{\n\"serverlist\"\n{{\n\"0\"\n{{\n\"endpoint\" \"{endpoint}\"\n\
         \"type\" \"websockets\"\n\"realm\" \"steamglobal\"\n\"wtd_load\" \"1\"\n}}\n}}\n}}"
    );
    let app = Router::new().fallback(answer_web).with_state(Arc::clone(world));
    tokio::spawn(async move { axum::serve(web, app).await });
    let world = Arc::clone(world);
    tokio::spawn(async move {
        while let Ok((stream, _)) = manager.accept().await {
            stream.set_nodelay(true).unwrap();
            tokio::spawn(serve(stream, Arc::clone(&world)));
        }
    });
    address
}

async fn answer_web(State(world): State<Shared>, request: Request) -> (StatusCode, String) {
    let mut world = look(&world);
    let address = request.uri().to_string();
    world.requests.push(address.clone());
    if address.contains("GetCMListForConnect") {
        if world.broken_lists > 0 {
            world.broken_lists -= 1;
            return (StatusCode::BAD_GATEWAY, String::new());
        }
        return (StatusCode::OK, world.list.clone());
    }
    let answers = world.web.iter_mut().find(|(method, _)| address.contains(**method));
    let Some((_, answers)) = answers else { return (StatusCode::NOT_FOUND, String::new()) };
    let answer = if answers.len() > 1 { answers.pop_front() } else { answers.front().cloned() };
    let (status, body) = answer.unwrap();
    (StatusCode::from_u16(status).unwrap(), body.to_string())
}

async fn serve(stream: TcpStream, world: Shared) {
    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else { return };
    let (orders, mut waiting) = mpsc::unbounded_channel();
    let connection = {
        let mut world = look(&world);
        world.connections += 1;
        world.open += 1;
        world.most_open = world.most_open.max(world.open);
        world.polls = 0;
        world.current = Some(orders);
        world.connections
    };
    loop {
        tokio::select! {
            frame = socket.next() => {
                let Some(Ok(frame)) = frame else { break };
                if let Frame::Binary(frame) = frame {
                    let answers = look(&world).receive(connection, &frame);
                    for answer in answers {
                        let _ = socket.send(Frame::binary(answer)).await;
                    }
                }
            }
            order = waiting.recv() => match order {
                Some(Order::Send(frame)) => { let _ = socket.send(Frame::binary(frame)).await; }
                Some(Order::Freeze) => sleep(Duration::from_secs(3600)).await,
                Some(Order::Close) | None => break,
            }
        }
    }
    look(&world).open -= 1;
}

fn frame(kind: u32, header: &Header, body: &[u8]) -> Vec<u8> {
    let header = header.encode_to_vec();
    let length = header.len() as u32;
    [&(kind | PROTOBUF).to_le_bytes(), &length.to_le_bytes(), &header[..], body].concat()
}

fn unframe(frame: &[u8]) -> (u32, &[u8], &[u8]) {
    let number = |at: usize| u32::from_le_bytes(frame[at..at + 4].try_into().unwrap());
    let (header, body) = frame[8..].split_at(number(4) as usize);
    (number(0) & !PROTOBUF, header, body)
}

/// Several messages in one, the way Steam sends large ones.
pub fn batch(messages: &[Vec<u8>]) -> Vec<u8> {
    let mut packer = GzEncoder::new(Vec::new(), Compression::fast());
    let mut size = 0;
    for message in messages {
        packer.write_all(&(message.len() as u32).to_le_bytes()).unwrap();
        packer.write_all(message).unwrap();
        size += 4 + message.len() as u32;
    }
    let body = Some(packer.finish().unwrap().into());
    frame(
        emsg::MULTI,
        &Header::default(),
        &Multi { size_unzipped: Some(size), body }.encode_to_vec(),
    )
}

impl World {
    pub fn named<'a>(&'a self, name: &'a str) -> impl DoubleEndedIterator<Item = &'a Received> {
        self.received.iter().filter(move |one| one.name == name)
    }

    pub fn count(&self, name: &str) -> usize {
        self.named(name).count()
    }

    /// The seconds between the messages with this name. Sockets can add a little to them.
    pub fn gaps(&self, name: &str) -> Vec<f64> {
        let times: Vec<_> = self.named(name).map(|one| one.at).collect();
        let gap = |pair: &[Instant]| (pair[1] - pair[0]).as_secs_f64().round();
        times.windows(2).map(gap).collect()
    }

    fn order(&self, order: Order) {
        self.current.as_ref().unwrap().send(order).unwrap();
    }

    /// Ends the current connection without a word.
    pub fn close(&self) {
        self.order(Order::Close);
    }

    /// Neither reads nor sends anything anymore.
    pub fn freeze(&self) {
        self.order(Order::Freeze);
    }

    pub fn send(&self, kind: u32, body: &impl Message) {
        self.order(Order::Send(self.steam_frame(kind, body)));
    }

    pub fn send_from_gc(&self, app: u32, kind: u32, body: &impl Message) {
        self.order(Order::Send(self.gc_frame(app, kind, None, &body.encode_to_vec())));
    }

    fn steam_frame(&self, kind: u32, body: &impl Message) -> Vec<u8> {
        let session_id = Some(self.connections as i32);
        let header = Header { steam_id: Some(BOT), session_id, ..Header::default() };
        frame(kind, &header, &body.encode_to_vec())
    }

    fn gc_frame(&self, app: u32, kind: u32, job: Option<u64>, body: &[u8]) -> Vec<u8> {
        let payload = frame(kind, &Header { target_job: job, ..Header::default() }, body);
        let envelope = GcEnvelope {
            app_id: Some(app),
            kind: Some(kind | PROTOBUF),
            payload: Some(payload.into()),
        };
        self.steam_frame(emsg::FROM_GC, &envelope)
    }

    /// Notes a message and returns the answers.
    fn receive(&mut self, connection: usize, packet: &[u8]) -> Vec<Vec<u8>> {
        let (kind, header, body) = unframe(packet);
        let fields = Header::decode(header).unwrap();
        let (name, answers) = match kind {
            emsg::SERVICE_METHOD_CALL | emsg::SERVICE_METHOD_CALL_NON_AUTHED => {
                let name = fields.target_job_name().to_owned();
                let (result, answer) = self.authenticate(&name, body);
                let header = Header {
                    target_job: fields.source_job,
                    result: Some(result),
                    ..Header::default()
                };
                (name, vec![frame(emsg::SERVICE_METHOD_RESPONSE, &header, &answer)])
            }
            emsg::TO_GC => {
                let payload = GcEnvelope::decode(body).unwrap().payload.unwrap();
                let (kind, header, body) = unframe(&payload);
                let job = Header::decode(header).unwrap().source_job;
                (format!("gc {kind}"), self.coordinate(kind, job, body).into_iter().collect())
            }
            emsg::LOG_ON => (kind.to_string(), self.log_on().into_iter().collect()),
            emsg::REQUEST_FRIEND_DATA => {
                let friends = RequestFriendData::decode(body).unwrap().friends;
                let persona = |id| Persona { steam_id: Some(id), name: Some("P".to_owned()) };
                let state = |id| PersonaState { friends: vec![persona(id)] };
                let states = friends.into_iter().map(state);
                let states = states.map(|state| self.steam_frame(emsg::PERSONA_STATE, &state));
                (kind.to_string(), states.collect())
            }
            _ => (kind.to_string(), vec![]),
        };
        let (header, body) = (header.to_vec(), body.to_vec());
        self.received.push(Received { at: Instant::now(), connection, name, header, body });
        answers
    }

    fn log_on(&mut self) -> Option<Vec<u8>> {
        let result = self.logons.pop_front().unwrap_or(1);
        let response = LogOnResponse {
            result: Some(result),
            heartbeat_seconds: Some(2),
            cell_id: Some(66),
            client_instance_id: Some(987_654_321_987),
            ..LogOnResponse::default()
        };
        (result != 0).then(|| self.steam_frame(emsg::LOG_ON_RESPONSE, &response))
    }

    fn authenticate(&mut self, method: &str, body: &[u8]) -> (i32, Vec<u8>) {
        let method = method.trim_start_matches("Authentication.").trim_end_matches("#1");
        let answer = match method {
            "GetPasswordRSAPublicKey" => {
                let key = PrivateDecryptingKey::generate(KeySize::Rsa2048).unwrap();
                let public: PublicKeyX509Der = key.public_key().as_der().unwrap();
                // What surrounds the modulus has a fixed size.
                let modulus = node::to_hex(&public.as_ref()[33..289]);
                self.key = Some(Pkcs1PrivateDecryptingKey::new(key).unwrap());
                RsaKeyResponse {
                    modulus: Some(modulus),
                    exponent: Some("010001".to_owned()),
                    timestamp: Some(123_456_789_012_345),
                }
                .encode_to_vec()
            }
            "BeginAuthSessionViaCredentials" => {
                let request = BeginAuthRequest::decode(body).unwrap();
                let encrypted = STANDARD.decode(request.encrypted_password()).unwrap();
                let mut text = vec![0; 256];
                let text = self.key.as_ref().unwrap().decrypt(&encrypted, &mut text).unwrap();
                self.passwords.push(String::from_utf8(text.to_vec()).unwrap());
                // By a code or a confirmation in the app, or without either.
                let kinds: &[i32] = if self.asks_for_code { &[3, 4] } else { &[1] };
                BeginAuthResponse {
                    client_id: Some(0x1234_5678_9abc_def0),
                    request_id: Some(vec![0, 255, 16]),
                    interval: Some(0.3),
                    confirmations: kinds
                        .iter()
                        .map(|kind| Confirmation { kind: Some(*kind) })
                        .collect(),
                    steam_id: Some(BOT),
                }
                .encode_to_vec()
            }
            "UpdateAuthSessionWithSteamGuardCode" => {
                let request = GuardCodeRequest::decode(body).unwrap();
                return (if request.code() == "RIGHT" { 1 } else { WRONG_CODE }, vec![]);
            }
            "PollAuthSessionStatus" => {
                self.polls += 1;
                let answer = if self.polls < 3 {
                    PollAuthResponse::default()
                } else {
                    PollAuthResponse {
                        refresh_token: Some(node::token("saved")),
                        new_guard_data: Some(node::token("machine")),
                        ..PollAuthResponse::default()
                    }
                };
                answer.encode_to_vec()
            }
            "GenerateAccessTokenForApp" => {
                let refresh_token = Some(node::token("renewed"));
                AccessTokenResponse { refresh_token }.encode_to_vec()
            }
            other => panic!("unknown method {other}"),
        };
        (1, answer)
    }

    fn coordinate(&mut self, kind: u32, job: Option<u64>, body: &[u8]) -> Option<Vec<u8>> {
        if self.coordinator_away {
            return None;
        }
        // The answers have the number after the request.
        match kind {
            gcmsg::HELLO => Some(self.gc_frame(DOTA, gcmsg::WELCOME, None, &[])),
            gcmsg::FIND_SOURCE_TV_GAMES => {
                let start = FindSourceTvGames::decode(body).unwrap().start_game();
                let page = self.source_tv?(start).encode_to_vec();
                Some(batch(&[self.gc_frame(DOTA, kind + 1, None, &page)]))
            }
            _ => Some(self.gc_frame(DOTA, kind + 1, job, self.answers.get(&kind)?)),
        }
    }
}
