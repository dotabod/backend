use std::time::Duration;

use dotabod_common::socket_client::Incoming;
use dotabod_steam::proto::{gcmsg, ProfileCard, SourceTvGame, SourceTvGames, SourceTvPlayer};
use dotabod_steam::{Environment, Link};
use futures_util::future::join_all;
use mongodb::bson::{doc, Bson, DateTime, Document};
use prost::Message;
use serde_json::{json, Value};
use tokio::time::{timeout, Instant};

use crate::fake::{look, until, World};
use crate::{failed, node, start};

const CARD: &str = "gc 7534";
const PAGE: &str = "gc 8009";
const NAMES: &str = "815";
const REALTIME: &str = "GetRealtimeStats";
const SUMMARIES: &str = "GetPlayerSummaries";

fn card(rank_tier: Option<u32>) -> Vec<u8> {
    ProfileCard { rank_tier, lifetime_games: Some(3), ..ProfileCard::default() }.encode_to_vec()
}

fn ids(cards: &Value) -> Vec<&Value> {
    cards[1].as_array().unwrap().iter().map(|card| &card["account_id"]).collect()
}

/// Every field is set, once with and once without its largest value.
#[tokio::test(start_paused = true)]
async fn replies_with_the_same_fields_as_node() {
    let ((card, card_reply), (matches, matches_reply)) =
        (node::answer("card"), node::answer("matches"));
    let answers = [(gcmsg::GET_PROFILE_CARD, card), (gcmsg::MATCHES_MINIMAL, matches)].into();
    let service = start(Environment::Other, World { answers, ..World::default() }).await;
    service.reach(Link::Ready).await;
    assert_eq!(service.ask("getCard", &[json!(5)]).await, json!([null, card_reply]));
    let request = json!({ "match_id": "8123456789" });
    let details = service.ask("getMatchMinimalDetails", &[request]).await;
    assert_eq!(details, json!([null, matches_reply]));
    assert_eq!(service.ask("getVersion", &[]).await, json!(["abc123"]));
}

#[tokio::test(start_paused = true)]
async fn gives_up_on_answers_that_do_not_come() {
    let service = start(Environment::Other, World::default()).await;
    for (name, argument) in [
        ("getCard", json!(5)),
        ("getPlayerSummaries", json!([5])),
        ("getUserSteamServer", json!(5)),
        ("getMatchMinimalDetails", json!({ "match_id": 5 })),
        ("getRealTimeStats", json!({ "match_id": "5" })),
        ("getCards", json!([5])),
    ] {
        assert_eq!(service.ask(name, &[argument]).await, failed("Steam not connected"), "{name}");
    }
    service.reach(Link::Ready).await;
    for (name, argument, error, seconds) in [
        ("getCard", json!(5), "Error getting medal", 1),
        ("getCard", json!("x"), "Error getting medal", 0),
        ("getUserSteamServer", json!(5), "Operation timed out", 30),
        ("getMatchMinimalDetails", json!({ "match_id": 5 }), "Operation timed out", 30),
        ("getRealTimeStats", json!({ "match_id": "5" }), "Match not found", 0),
    ] {
        let started = Instant::now();
        assert_eq!(service.ask(name, &[argument]).await, failed(error), "{name}");
        assert_eq!(started.elapsed().as_secs(), seconds, "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn answers_many_requests_that_end_together() {
    let service = start(Environment::Other, World::default()).await;
    service.reach(Link::Ready).await;
    let account = [json!(5)];
    let answers = join_all((0..500).map(|_| service.ask("getCard", &account))).await;
    assert!(answers.iter().all(|answer| *answer == failed("Error getting medal")));
}

#[tokio::test(start_paused = true)]
async fn reads_saved_cards_and_replaces_old_ones() {
    let answers = [(gcmsg::GET_PROFILE_CARD, card(None))].into();
    let service = start(Environment::Other, World { answers, ..World::default() }).await;
    let now = DateTime::now().timestamp_millis();
    let saved = |id: Bson, minutes: i64| {
        let created = DateTime::from_millis(now - minutes * 60_000);
        doc! { "account_id": id, "createdAt": created, "lifetime_games": 9, "rank_tier": 11 }
    };
    let found = vec![saved(1.into(), 5), saved(Bson::Double(f64::from(u32::MAX)), 11)];
    service.database.lock().unwrap().saved.insert("cards", found);
    service.reach(Link::Ready).await;

    let accounts = json!([1, u32::MAX, 0, null]);
    let cards = service.ask("getCards", &[accounts, json!(false)]).await;
    assert_eq!(ids(&cards), [&json!(1), &json!(u32::MAX), &json!(0), &json!(null)]);
    let ranks: Vec<_> = (0..4).map(|index| cards[1][index]["rank_tier"].clone()).collect();
    assert_eq!(ranks, [json!(11), json!(0), json!(-10), json!(-10)]);
    assert_eq!(look(&service.world).count(CARD), 1);
    {
        let database = service.database.lock().unwrap();
        let huge = Bson::Double(f64::from(u32::MAX));
        let filter = doc! { "account_id": { "$in": [1, huge.clone()] } };
        assert_eq!(database.searches, [("cards".to_owned(), filter)]);
        let [(collection, update)] = &database.updates[..] else { panic!("one card is saved") };
        assert_eq!(collection, "cards");
        assert_eq!(update.get_document("q").unwrap(), &doc! { "account_id": huge.clone() });
        assert_eq!(update.get("upsert"), Some(&Bson::Boolean(true)));
        let card = update.get_document("u").unwrap().get_document("$set").unwrap();
        assert_eq!(card.get("account_id"), Some(&huge));
        assert_eq!(card.get("rank_tier"), Some(&Bson::Int32(0)));
        assert_eq!(card.get("badge_points"), Some(&Bson::Null));
        assert!(card.get_datetime("createdAt").is_ok());
    }

    let cards = service.ask("getCards", &[json!([1]), json!(true)]).await;
    assert_eq!(cards[1][0]["rank_tier"], json!(0));
    assert_eq!(look(&service.world).count(CARD), 2);
}

#[tokio::test(start_paused = true)]
async fn saves_a_card_once_for_requests_at_the_same_time() {
    let answers = [(gcmsg::GET_PROFILE_CARD, card(Some(80)))].into();
    let service = start(Environment::Other, World { answers, ..World::default() }).await;
    service.reach(Link::Ready).await;
    let accounts = [json!([7]), json!(true)];
    let (first, second) =
        tokio::join!(service.ask("getCards", &accounts), service.ask("getCards", &accounts));
    assert_eq!(first[1][0]["rank_tier"], json!(80));
    assert_eq!(first, second);
    assert_eq!(updates(&service).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn remembers_names_and_countries_of_players() {
    let players = json!({ "response": { "players": [
        { "steamid": "76561197960265733", "personaname": "Web", "loccountrycode": "se" },
        { "steamid": 7 },
    ] } });
    let web = [(SUMMARIES, [(200, players)].into())].into();
    let service = start(Environment::Other, World { web, ..World::default() }).await;
    service.reach(Link::Ready).await;
    let expected = json!([null, [
        { "account_id": 5, "country_code": "SE", "persona_name": "P" },
        { "account_id": 6, "country_code": null, "persona_name": "P" },
    ]]);
    let accounts = [json!([5, 6, 5, 0, "x", -1])];
    for _ in 0..2 {
        assert_eq!(service.ask("getPlayerSummaries", &accounts).await, expected);
    }
    let lookups = |world: &World| {
        let web = world.requests.iter().filter(|request| request.contains(SUMMARIES));
        (world.count(NAMES), web.count())
    };
    assert_eq!(lookups(&look(&service.world)), (1, 1));
}

fn live_match(has_heroes: bool) -> Value {
    let player = |slot: i32| {
        json!({
            "accountid": 100 + slot, "heroid": if has_heroes { slot + 1 } else { 0 }, "team_slot": slot
        })
    };
    let team = || json!({ "players": (0..5).rev().map(player).collect::<Vec<_>>() });
    json!({ "match": { "match_id": "0", "game_mode": 22 }, "teams": [team(), team()] })
}

fn updates(service: &crate::Service) -> Vec<Document> {
    let updates = service.database.lock().unwrap().updates.clone();
    updates.into_iter().map(|(_, update)| update).collect()
}

#[tokio::test(start_paused = true)]
async fn follows_a_match_until_the_heroes_are_known() {
    let live =
        [(400, json!({})), (429, json!({})), (200, live_match(false)), (200, live_match(true))];
    let web = [(REALTIME, live.into())].into();
    let mut service = start(Environment::Production, World { web, ..World::default() }).await;
    service.reach(Link::Ready).await;

    let request =
        [json!({ "match_id": "8123", "steam_server_id": "90071996842377217", "token": "user" })];
    let started = Instant::now();
    let (first, second) = tokio::join!(
        service.ask("getRealTimeStats", &request),
        service.ask("getRealTimeStats", &request)
    );
    // One retry, and the longer wait that Steam asked for.
    assert_eq!(started.elapsed().as_secs(), 5 + 10 + 5);
    assert_eq!(first, second);
    let game = &first[1];
    let details =
        json!({ "match_id": "8123", "game_mode": 22, "server_steam_id": "90071996842377217" });
    assert_eq!(game["match"], details);
    assert_eq!(game["teams"][1]["players"][0]["team_slot"], json!(0));

    let event = timeout(Duration::from_secs(60), service.events.recv()).await.unwrap();
    let args = vec![json!({ "matchId": "8123", "token": "user" })];
    assert_eq!(event, Some(Incoming::Event { name: "saveHeroesForMatchId".to_owned(), args }));
    let updates = updates(&service);
    assert_eq!(updates.len(), 2);
    for (update, hero) in updates.iter().zip([0, 1]) {
        assert_eq!(update.get_document("q").unwrap(), &doc! { "match.match_id": "8123" });
        let update = update.get_document("u").unwrap();
        let teams = update.get_document("$set").unwrap().get_array("teams").unwrap();
        let players = teams[0].as_document().unwrap().get_array("players").unwrap();
        let player = doc! { "accountid": 100, "heroid": hero, "team_slot": 0 };
        assert_eq!(players[0], Bson::Document(player));
        let new = update.get_document("$setOnInsert").unwrap();
        assert!(new.get_datetime("createdAt").is_ok());
        assert_eq!(new.get_document("match").unwrap().get_str("match_id").unwrap(), "8123");
    }
    let requests = look(&service.world).requests.clone();
    let asked: Vec<_> = requests.iter().filter(|request| request.contains(REALTIME)).collect();
    assert_eq!(asked.len(), 4);
    assert!(asked[0].ends_with("?key=K&server_steam_id=90071996842377217"), "{}", asked[0]);
}

const PLAYERS: u32 = 10;
/// Far above 32 bits, where a shortened ID would look the same.
const HIGH: u64 = 2 << 32;

fn source_tv_page(start: u32) -> SourceTvGames {
    let game = |index: u32| {
        let id = HIGH + u64::from(start + index);
        let player =
            |slot| SourceTvPlayer { account_id: Some(u32::MAX - slot), hero_id: Some(slot) };
        SourceTvGame {
            server_steam_id: Some(90_071_996_842_377_217),
            lobby_id: Some(id),
            match_id: Some(id),
            average_mmr: Some(9000),
            spectators: Some(3),
            players: (0..PLAYERS).map(player).collect(),
            ..SourceTvGame::default()
        }
    };
    SourceTvGames {
        league_id: Some(0),
        start_game: Some(start),
        games: (0..10).map(game).collect(),
    }
}

#[tokio::test(start_paused = true)]
async fn saves_the_live_matches_of_every_page() {
    let world = World { source_tv: Some(source_tv_page), ..World::default() };
    let service = start(Environment::Production, world).await;
    service.reach(Link::Ready).await;
    service.until("the second poll", |world| world.count(PAGE) == 11).await;
    let updates = updates(&service);
    assert_eq!(updates.len(), 100);
    let huge = |value: u32| Bson::Double(f64::from(value));
    let update = &updates[42];
    let match_id = (HIGH + 42).to_string();
    assert_eq!(update.get_document("q").unwrap(), &doc! { "match.match_id": &match_id });
    let content = update.get_document("u").unwrap();
    let set = content.get_document("$set").unwrap();
    assert_eq!(set.get("average_mmr"), Some(&Bson::Int32(9000)));
    assert_eq!(set.get("spectators"), Some(&Bson::Int32(3)));
    let players = set.get_array("players").unwrap();
    assert_eq!(players.len(), PLAYERS as usize);
    assert_eq!(players[1], doc! { "accountid": huge(u32::MAX - 1), "heroid": 1 }.into());
    let new = content.get_document("$setOnInsert").unwrap();
    assert!(new.get_datetime("createdAt").is_ok());
    assert_eq!(new.get("match.game_mode"), Some(&Bson::Null));
    assert_eq!(new.get_str("match.match_id").unwrap(), match_id);
    assert_eq!(new.get_str("match.server_steam_id").unwrap(), "90071996842377217");
}

#[tokio::test(start_paused = true)]
async fn saves_nothing_if_a_page_is_missing() {
    // The page that ends a poll never comes.
    let pages = |start| if start == 90 { SourceTvGames::default() } else { source_tv_page(start) };
    let world = World { source_tv: Some(pages), ..World::default() };
    let service = start(Environment::Production, world).await;
    until(&service.world, "the second poll", |world| world.count(PAGE) >= 20).await;
    assert!(updates(&service).is_empty());
}
