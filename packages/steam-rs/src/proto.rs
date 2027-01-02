//! The Steam and Dota messages this service uses, from the public domain definitions at
//! <https://github.com/SteamDatabase/Protobufs>. Fields nobody reads are left out, except in
//! messages that are passed on whole.

use prost::bytes::Bytes;
use prost::Message;
use serde::{Serialize, Serializer};

pub const NO_JOB: u64 = u64::MAX;

/// Message types of the connection to Steam.
pub mod emsg {
    pub const MULTI: u32 = 1;
    pub const SERVICE_METHOD_RESPONSE: u32 = 147;
    pub const SERVICE_METHOD_CALL: u32 = 151;
    pub const HEARTBEAT: u32 = 703;
    pub const LOG_OFF: u32 = 706;
    pub const LOG_ON_RESPONSE: u32 = 751;
    pub const LOGGED_OFF: u32 = 757;
    pub const PERSONA_STATE: u32 = 766;
    pub const REQUEST_FRIEND_DATA: u32 = 815;
    pub const GAMES_PLAYED: u32 = 5410;
    pub const TO_GC: u32 = 5452;
    pub const FROM_GC: u32 = 5453;
    pub const LOG_ON: u32 = 5514;
    pub const SERVICE_METHOD_CALL_NON_AUTHED: u32 = 9804;
    pub const HELLO: u32 = 9805;
}

/// Message types of the Dota 2 Game Coordinator.
pub mod gcmsg {
    pub const WELCOME: u32 = 4004;
    pub const HELLO: u32 = 4006;
    pub const CONNECTION_STATUS: u32 = 4009;
    pub const SPECTATE_FRIEND: u32 = 7073;
    pub const GET_PROFILE_CARD: u32 = 7534;
    pub const FIND_SOURCE_TV_GAMES: u32 = 8009;
    pub const SOURCE_TV_GAMES: u32 = 8010;
    pub const MATCHES_MINIMAL: u32 = 8063;
}

#[derive(Clone, PartialEq, Message)]
pub struct Header {
    #[prost(fixed64, optional, tag = "1")]
    pub steam_id: Option<u64>,
    #[prost(int32, optional, tag = "2")]
    pub session_id: Option<i32>,
    #[prost(uint32, optional, tag = "3")]
    pub routing_app_id: Option<u32>,
    #[prost(fixed64, optional, tag = "10")]
    pub source_job: Option<u64>,
    #[prost(fixed64, optional, tag = "11")]
    pub target_job: Option<u64>,
    #[prost(string, optional, tag = "12")]
    pub target_job_name: Option<String>,
    #[prost(int32, optional, tag = "13", default = "2")]
    pub result: Option<i32>,
    #[prost(string, optional, tag = "14")]
    pub error_message: Option<String>,
    #[prost(uint32, optional, tag = "32")]
    pub realm: Option<u32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Multi {
    #[prost(uint32, optional, tag = "1")]
    pub size_unzipped: Option<u32>,
    #[prost(bytes = "bytes", optional, tag = "2")]
    pub body: Option<Bytes>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Empty {}

#[derive(Clone, PartialEq, Message)]
pub struct Hello {
    #[prost(uint32, optional, tag = "1")]
    pub protocol_version: Option<u32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct IpAddress {
    #[prost(fixed32, optional, tag = "1")]
    pub v4: Option<u32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct LogOn {
    #[prost(uint32, optional, tag = "1")]
    pub protocol_version: Option<u32>,
    #[prost(uint32, optional, tag = "3")]
    pub cell_id: Option<u32>,
    #[prost(uint32, optional, tag = "4")]
    pub last_session_id: Option<u32>,
    #[prost(string, optional, tag = "6")]
    pub client_language: Option<String>,
    #[prost(uint32, optional, tag = "7")]
    pub client_os_type: Option<u32>,
    #[prost(bool, optional, tag = "8")]
    pub should_remember_password: Option<bool>,
    #[prost(message, optional, tag = "11")]
    pub obfuscated_private_ip: Option<IpAddress>,
    #[prost(bytes = "vec", optional, tag = "30")]
    pub machine_id: Option<Vec<u8>>,
    #[prost(uint32, optional, tag = "33")]
    pub chat_mode: Option<u32>,
    #[prost(string, optional, tag = "96")]
    pub machine_name: Option<String>,
    #[prost(uint64, optional, tag = "100")]
    pub client_instance_id: Option<u64>,
    #[prost(bool, optional, tag = "102")]
    pub supports_rate_limit_response: Option<bool>,
    #[prost(string, optional, tag = "108")]
    pub access_token: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct LogOnResponse {
    #[prost(int32, optional, tag = "1", default = "2")]
    pub result: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    pub heartbeat_seconds: Option<i32>,
    #[prost(uint32, optional, tag = "7")]
    pub cell_id: Option<u32>,
    #[prost(fixed64, optional, tag = "20")]
    pub steam_id: Option<u64>,
    #[prost(uint64, optional, tag = "27")]
    pub client_instance_id: Option<u64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct LoggedOff {
    #[prost(int32, optional, tag = "1", default = "2")]
    pub result: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GamesPlayed {
    #[prost(message, repeated, tag = "1")]
    pub games: Vec<GamePlayed>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GamePlayed {
    #[prost(fixed64, optional, tag = "2")]
    pub game_id: Option<u64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GcEnvelope {
    #[prost(uint32, optional, tag = "1")]
    pub app_id: Option<u32>,
    #[prost(uint32, optional, tag = "2")]
    pub kind: Option<u32>,
    #[prost(bytes = "bytes", optional, tag = "3")]
    pub payload: Option<Bytes>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RequestFriendData {
    #[prost(uint32, optional, tag = "1")]
    pub flags: Option<u32>,
    #[prost(fixed64, repeated, packed = "false", tag = "2")]
    pub friends: Vec<u64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PersonaState {
    #[prost(message, repeated, tag = "2")]
    pub friends: Vec<Persona>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Persona {
    #[prost(fixed64, optional, tag = "1")]
    pub steam_id: Option<u64>,
    #[prost(string, optional, tag = "15")]
    pub name: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RsaKeyRequest {
    #[prost(string, optional, tag = "1")]
    pub account_name: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct RsaKeyResponse {
    #[prost(string, optional, tag = "1")]
    pub modulus: Option<String>,
    #[prost(string, optional, tag = "2")]
    pub exponent: Option<String>,
    #[prost(uint64, optional, tag = "3")]
    pub timestamp: Option<u64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct DeviceDetails {
    #[prost(string, optional, tag = "1")]
    pub name: Option<String>,
    #[prost(int32, optional, tag = "2")]
    pub platform_type: Option<i32>,
    #[prost(int32, optional, tag = "3")]
    pub os_type: Option<i32>,
    #[prost(uint32, optional, tag = "4")]
    pub gaming_device_type: Option<u32>,
    #[prost(bytes = "vec", optional, tag = "6")]
    pub machine_id: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct BeginAuthRequest {
    #[prost(string, optional, tag = "2")]
    pub account_name: Option<String>,
    #[prost(string, optional, tag = "3")]
    pub encrypted_password: Option<String>,
    #[prost(uint64, optional, tag = "4")]
    pub encryption_timestamp: Option<u64>,
    #[prost(bool, optional, tag = "5")]
    pub remember_login: Option<bool>,
    #[prost(int32, optional, tag = "7")]
    pub persistence: Option<i32>,
    #[prost(string, optional, tag = "8")]
    pub website_id: Option<String>,
    #[prost(message, optional, tag = "9")]
    pub device: Option<DeviceDetails>,
    #[prost(bytes = "vec", optional, tag = "10")]
    pub guard_data: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct BeginAuthResponse {
    #[prost(uint64, optional, tag = "1")]
    pub client_id: Option<u64>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub request_id: Option<Vec<u8>>,
    #[prost(float, optional, tag = "3")]
    pub interval: Option<f32>,
    #[prost(message, repeated, tag = "4")]
    pub confirmations: Vec<Confirmation>,
    #[prost(uint64, optional, tag = "5")]
    pub steam_id: Option<u64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Confirmation {
    #[prost(int32, optional, tag = "1")]
    pub kind: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GuardCodeRequest {
    #[prost(uint64, optional, tag = "1")]
    pub client_id: Option<u64>,
    #[prost(fixed64, optional, tag = "2")]
    pub steam_id: Option<u64>,
    #[prost(string, optional, tag = "3")]
    pub code: Option<String>,
    #[prost(int32, optional, tag = "4")]
    pub kind: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PollAuthRequest {
    #[prost(uint64, optional, tag = "1")]
    pub client_id: Option<u64>,
    #[prost(bytes = "vec", optional, tag = "2")]
    pub request_id: Option<Vec<u8>>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PollAuthResponse {
    #[prost(uint64, optional, tag = "1")]
    pub new_client_id: Option<u64>,
    #[prost(string, optional, tag = "3")]
    pub refresh_token: Option<String>,
    #[prost(string, optional, tag = "7")]
    pub new_guard_data: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AccessTokenRequest {
    #[prost(string, optional, tag = "1")]
    pub refresh_token: Option<String>,
    #[prost(fixed64, optional, tag = "2")]
    pub steam_id: Option<u64>,
    #[prost(int32, optional, tag = "3")]
    pub renewal_type: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AccessTokenResponse {
    #[prost(string, optional, tag = "2")]
    pub refresh_token: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ConnectionStatus {
    /// Zero means that there is a session.
    #[prost(int32, optional, tag = "1")]
    pub status: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SpectateFriend {
    #[prost(fixed64, optional, tag = "1")]
    pub steam_id: Option<u64>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SpectateFriendResponse {
    #[prost(fixed64, optional, tag = "4")]
    pub server_steam_id: Option<u64>,
    #[prost(int32, optional, tag = "5")]
    pub watch_live_result: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct FindSourceTvGames {
    #[prost(string, optional, tag = "1")]
    pub search_key: Option<String>,
    #[prost(uint32, optional, tag = "2")]
    pub league_id: Option<u32>,
    #[prost(uint32, optional, tag = "3")]
    pub hero_id: Option<u32>,
    #[prost(uint32, optional, tag = "4")]
    pub start_game: Option<u32>,
    #[prost(uint32, optional, tag = "5")]
    pub game_list_index: Option<u32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SourceTvGames {
    #[prost(uint32, optional, tag = "2")]
    pub league_id: Option<u32>,
    #[prost(uint32, optional, tag = "4")]
    pub start_game: Option<u32>,
    #[prost(message, repeated, tag = "7")]
    pub games: Vec<SourceTvGame>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SourceTvGame {
    #[prost(uint64, optional, tag = "3")]
    pub server_steam_id: Option<u64>,
    #[prost(uint64, optional, tag = "4")]
    pub lobby_id: Option<u64>,
    #[prost(uint32, optional, tag = "6")]
    pub lobby_type: Option<u32>,
    #[prost(uint32, optional, tag = "9")]
    pub spectators: Option<u32>,
    #[prost(uint32, optional, tag = "10")]
    pub game_mode: Option<u32>,
    #[prost(uint32, optional, tag = "11")]
    pub average_mmr: Option<u32>,
    #[prost(uint64, optional, tag = "12")]
    pub match_id: Option<u64>,
    #[prost(message, repeated, tag = "22")]
    pub players: Vec<SourceTvPlayer>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SourceTvPlayer {
    #[prost(uint32, optional, tag = "1")]
    pub account_id: Option<u32>,
    #[prost(uint32, optional, tag = "2")]
    pub hero_id: Option<u32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GetProfileCard {
    #[prost(uint32, optional, tag = "1")]
    pub account_id: Option<u32>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct ProfileCard {
    #[prost(uint32, optional, tag = "1")]
    pub account_id: Option<u32>,
    #[prost(message, repeated, tag = "3")]
    pub slots: Vec<CardSlot>,
    #[prost(uint32, optional, tag = "4")]
    pub badge_points: Option<u32>,
    #[prost(uint32, optional, tag = "5")]
    pub event_points: Option<u32>,
    #[prost(uint32, optional, tag = "6")]
    pub event_id: Option<u32>,
    #[prost(message, optional, tag = "7")]
    pub recent_battle_cup_victory: Option<BattleCupVictory>,
    #[prost(uint32, optional, tag = "8")]
    pub rank_tier: Option<u32>,
    #[prost(uint32, optional, tag = "9")]
    pub leaderboard_rank: Option<u32>,
    #[prost(bool, optional, tag = "10")]
    pub is_plus_subscriber: Option<bool>,
    #[prost(uint32, optional, tag = "11")]
    pub plus_original_start_date: Option<u32>,
    #[prost(uint32, optional, tag = "12")]
    pub rank_tier_score: Option<u32>,
    #[prost(uint32, optional, tag = "13")]
    pub previous_rank_tier: Option<u32>,
    #[prost(uint32, optional, tag = "14")]
    pub rank_tier_mmr_type: Option<u32>,
    #[prost(uint32, optional, tag = "17")]
    pub leaderboard_rank_core: Option<u32>,
    #[prost(uint32, optional, tag = "21")]
    pub rank_tier_peak: Option<u32>,
    #[prost(uint32, optional, tag = "23")]
    pub title: Option<u32>,
    #[prost(uint64, optional, tag = "24")]
    #[serde(serialize_with = "long")]
    pub favorite_team_packed: Option<u64>,
    #[prost(uint32, optional, tag = "25")]
    pub lifetime_games: Option<u32>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct CardSlot {
    #[prost(uint32, optional, tag = "1")]
    pub slot_id: Option<u32>,
    #[prost(message, optional, tag = "2")]
    pub trophy: Option<CardTrophy>,
    #[prost(message, optional, tag = "3")]
    pub stat: Option<CardStat>,
    #[prost(message, optional, tag = "4")]
    pub item: Option<CardItem>,
    #[prost(message, optional, tag = "5")]
    pub hero: Option<CardHero>,
    #[prost(message, optional, tag = "6")]
    pub emoticon: Option<CardEmoticon>,
    #[prost(message, optional, tag = "7")]
    pub team: Option<CardTeam>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct CardTrophy {
    #[prost(uint32, optional, tag = "1")]
    pub trophy_id: Option<u32>,
    #[prost(uint32, optional, tag = "2")]
    pub trophy_score: Option<u32>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct CardStat {
    #[prost(int32, optional, tag = "1", default = "3")]
    #[serde(serialize_with = "or_wins")]
    pub stat_id: Option<i32>,
    #[prost(uint32, optional, tag = "2")]
    pub stat_score: Option<u32>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct CardItem {
    #[prost(bytes = "vec", optional, tag = "1")]
    #[serde(serialize_with = "byte_buffer")]
    pub serialized_item: Option<Vec<u8>>,
    #[prost(uint64, optional, tag = "2")]
    #[serde(serialize_with = "long")]
    pub item_id: Option<u64>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct CardHero {
    #[prost(uint32, optional, tag = "1")]
    pub hero_id: Option<u32>,
    #[prost(uint32, optional, tag = "2")]
    pub hero_wins: Option<u32>,
    #[prost(uint32, optional, tag = "3")]
    pub hero_losses: Option<u32>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct CardEmoticon {
    #[prost(uint32, optional, tag = "1")]
    pub emoticon_id: Option<u32>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct CardTeam {
    #[prost(uint32, optional, tag = "1")]
    pub team_id: Option<u32>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct BattleCupVictory {
    #[prost(uint32, optional, tag = "1")]
    pub account_id: Option<u32>,
    #[prost(uint32, optional, tag = "2")]
    pub win_date: Option<u32>,
    #[prost(uint32, optional, tag = "3")]
    pub valid_until: Option<u32>,
    #[prost(uint32, optional, tag = "4")]
    pub skill_level: Option<u32>,
    #[prost(uint32, optional, tag = "5")]
    pub tournament_id: Option<u32>,
    #[prost(uint32, optional, tag = "6")]
    pub division_id: Option<u32>,
    #[prost(uint32, optional, tag = "7")]
    pub team_id: Option<u32>,
    #[prost(uint32, optional, tag = "8")]
    pub streak: Option<u32>,
    #[prost(uint32, optional, tag = "9")]
    pub trophy_id: Option<u32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct MatchesMinimalRequest {
    #[prost(uint64, repeated, packed = "false", tag = "1")]
    pub match_ids: Vec<u64>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct MatchesMinimal {
    #[prost(message, repeated, tag = "1")]
    pub matches: Vec<MatchMinimal>,
    #[prost(bool, optional, tag = "2")]
    pub last_match: Option<bool>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct MatchMinimal {
    #[prost(uint64, optional, tag = "1")]
    #[serde(serialize_with = "long")]
    pub match_id: Option<u64>,
    #[prost(fixed32, optional, tag = "2")]
    pub start_time: Option<u32>,
    #[prost(uint32, optional, tag = "3")]
    pub duration: Option<u32>,
    #[prost(int32, optional, tag = "4")]
    #[serde(serialize_with = "or_zero")]
    pub game_mode: Option<i32>,
    #[prost(message, repeated, tag = "6")]
    pub players: Vec<MatchPlayer>,
    #[prost(message, optional, tag = "7")]
    pub tourney: Option<Tourney>,
    #[prost(int32, optional, tag = "8")]
    #[serde(serialize_with = "or_zero")]
    pub match_outcome: Option<i32>,
    #[prost(uint32, optional, tag = "9")]
    pub radiant_score: Option<u32>,
    #[prost(uint32, optional, tag = "10")]
    pub dire_score: Option<u32>,
    #[prost(uint32, optional, tag = "11")]
    pub lobby_type: Option<u32>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct MatchPlayer {
    #[prost(uint32, optional, tag = "1")]
    pub account_id: Option<u32>,
    #[prost(uint32, optional, tag = "2")]
    pub hero_id: Option<u32>,
    #[prost(uint32, optional, tag = "3")]
    pub kills: Option<u32>,
    #[prost(uint32, optional, tag = "4")]
    pub deaths: Option<u32>,
    #[prost(uint32, optional, tag = "5")]
    pub assists: Option<u32>,
    #[prost(uint32, repeated, packed = "false", tag = "6")]
    pub items: Vec<u32>,
    #[prost(uint32, optional, tag = "7")]
    pub player_slot: Option<u32>,
    #[prost(string, optional, tag = "8")]
    pub pro_name: Option<String>,
    #[prost(uint32, optional, tag = "9")]
    pub level: Option<u32>,
    #[prost(int32, optional, tag = "10")]
    #[serde(serialize_with = "or_zero")]
    pub team_number: Option<i32>,
}

#[derive(Clone, PartialEq, Message, Serialize)]
pub struct Tourney {
    #[prost(uint32, optional, tag = "1")]
    pub league_id: Option<u32>,
    #[prost(uint32, optional, tag = "8")]
    pub series_type: Option<u32>,
    #[prost(uint32, optional, tag = "9")]
    pub series_game: Option<u32>,
    #[prost(uint32, optional, tag = "10")]
    pub weekend_tourney_tournament_id: Option<u32>,
    #[prost(uint32, optional, tag = "11")]
    pub weekend_tourney_season_trophy_id: Option<u32>,
    #[prost(uint32, optional, tag = "12")]
    pub weekend_tourney_division: Option<u32>,
    #[prost(uint32, optional, tag = "13")]
    pub weekend_tourney_skill_level: Option<u32>,
    #[prost(uint32, optional, tag = "2")]
    pub radiant_team_id: Option<u32>,
    #[prost(string, optional, tag = "3")]
    pub radiant_team_name: Option<String>,
    #[prost(fixed64, optional, tag = "4")]
    #[serde(serialize_with = "long")]
    pub radiant_team_logo: Option<u64>,
    #[prost(string, optional, tag = "14")]
    pub radiant_team_logo_url: Option<String>,
    #[prost(uint32, optional, tag = "5")]
    pub dire_team_id: Option<u32>,
    #[prost(string, optional, tag = "6")]
    pub dire_team_name: Option<String>,
    #[prost(fixed64, optional, tag = "7")]
    #[serde(serialize_with = "long")]
    pub dire_team_logo: Option<u64>,
    #[prost(string, optional, tag = "15")]
    pub dire_team_logo_url: Option<String>,
}

/// How a 64-bit ID of the `long` package looks in JSON and in the database.
#[derive(Serialize)]
struct Long {
    low: i32,
    high: i32,
    unsigned: bool,
}

fn long<S: Serializer>(value: &Option<u64>, serializer: S) -> Result<S::Ok, S::Error> {
    let long = |value| Long { low: value as i32, high: (value >> 32) as i32, unsigned: true };
    value.map(long).serialize(serializer)
}

/// How a buffer of the `bytebuffer` package looks.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ByteBuffer<'a> {
    buffer: Raw<'a>,
    offset: i32,
    marked_offset: i32,
    limit: usize,
    little_endian: bool,
    no_assert: bool,
}

struct Raw<'a>(&'a [u8]);

impl Serialize for Raw<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(self.0)
    }
}

fn byte_buffer<S: Serializer>(value: &Option<Vec<u8>>, serializer: S) -> Result<S::Ok, S::Error> {
    let buffer = value.as_deref().map(|bytes| ByteBuffer {
        buffer: Raw(bytes),
        offset: 0,
        marked_offset: -1,
        limit: bytes.len(),
        little_endian: true,
        no_assert: false,
    });
    buffer.serialize(serializer)
}

// Only fields with a default in the definition get one when they are missing. Others are null.

fn or_zero<S: Serializer>(value: &Option<i32>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_i32(value.unwrap_or(0))
}

fn or_wins<S: Serializer>(value: &Option<i32>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_i32(value.unwrap_or(3))
}
