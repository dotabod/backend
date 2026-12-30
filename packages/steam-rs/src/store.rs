//! The `cards` and `delayedGames` collections in MongoDB, which the Node services also read.

use std::time::Duration;

use futures_util::TryStreamExt;
use mongodb::bson::{doc, Bson, DateTime, Document};
use mongodb::options::{ClientOptions, ServerAddress, Tls, TlsOptions};
use mongodb::{Client, Collection, Database};
use tokio::sync::OnceCell;

use crate::js::number;
use crate::source_tv::Game;

const NO_SERVER_AFTER: Duration = Duration::from_secs(30);

pub struct Store {
    url: Option<String>,
    database: OnceCell<Database>,
}

fn text(error: mongodb::error::Error) -> String {
    error.to_string()
}

impl Store {
    pub fn new(url: Option<String>) -> Self {
        Self { url: url.filter(|url| !url.is_empty()), database: OnceCell::new() }
    }

    /// The driver reconnects by itself. Only a failed address lookup has to be repeated.
    async fn database(&self) -> Result<&Database, String> {
        self.database.get_or_try_init(|| self.connect()).await
    }

    async fn connect(&self) -> Result<Database, String> {
        let url = self.url.as_ref().ok_or("MONGO_URL not set")?;
        // The driver's own message can quote the address, which holds the password.
        let options = ClientOptions::parse(url).await;
        let mut options = options.map_err(|_| "MONGO_URL is not usable".to_owned())?;
        let is_atlas = |address: &ServerAddress| {
            matches!(address, ServerAddress::Tcp { host, .. }
                if host == "mongodb.net" || host.ends_with(".mongodb.net"))
        };
        if options.tls.is_none() && options.hosts.iter().any(is_atlas) {
            options.tls = Some(Tls::Enabled(TlsOptions::default()));
        }
        options.server_selection_timeout = Some(NO_SERVER_AFTER);
        let name = options.default_database.clone().unwrap_or_else(|| "test".to_owned());
        Ok(Client::with_options(options).map_err(text)?.database(&name))
    }

    async fn collection(&self, name: &str) -> Result<Collection<Document>, String> {
        Ok(self.database().await?.collection(name))
    }

    /// Newer cards come last.
    pub async fn cards(&self, accounts: &[u32]) -> Result<Vec<Document>, String> {
        let accounts: Vec<_> = accounts.iter().map(|id| number(f64::from(*id))).collect();
        let found = self
            .collection("cards")
            .await?
            .find(doc! { "account_id": { "$in": accounts } })
            .sort(doc! { "createdAt": 1 })
            .await
            .map_err(text)?;
        found.try_collect().await.map_err(text)
    }

    pub async fn save_card(&self, account: u32, card: &Document) -> Result<(), String> {
        let filter = doc! { "account_id": number(f64::from(account)) };
        let cards = self.collection("cards").await?;
        cards.update_one(filter, doc! { "$set": card }).upsert(true).await.map_err(text)?;
        Ok(())
    }

    pub async fn game(&self, match_id: &str) -> Result<Option<Document>, String> {
        let games = self.collection("delayedGames").await?;
        games.find_one(doc! { "match.match_id": match_id }).await.map_err(text)
    }

    /// Saves the players of both teams, and the match itself if it is new.
    pub async fn save_game(&self, match_id: &str, game: &Document) -> Result<(), String> {
        let field = |key| game.get(key).cloned().unwrap_or(Bson::Null);
        let update = doc! {
            "$set": { "teams": field("teams") },
            "$setOnInsert": { "createdAt": DateTime::now(), "match": field("match") },
        };
        let games = self.collection("delayedGames").await?;
        let filter = doc! { "match.match_id": match_id };
        games.update_one(filter, update).upsert(true).await.map_err(text)?;
        Ok(())
    }

    /// Saves many matches at once. The driver's own bulk write needs MongoDB 8.
    pub async fn save_source_tv(&self, at: DateTime, games: &[Game]) -> Result<(), String> {
        let updates: Vec<_> = games
            .iter()
            .map(|game| {
                doc! {
                    "q": { "match.match_id": &game.match_id },
                    "u": {
                        "$set": {
                            "average_mmr": optional(game.average_mmr),
                            "players": players(game),
                            "spectators": optional(game.spectators),
                        },
                        "$setOnInsert": {
                            "createdAt": at,
                            "match.game_mode": optional(game.game_mode),
                            "match.lobby_type": optional(game.lobby_type),
                            "match.match_id": &game.match_id,
                            "match.server_steam_id": &game.server_steam_id,
                        },
                    },
                    "upsert": true,
                }
            })
            .collect();
        let command = doc! { "update": "delayedGames", "updates": updates };
        let reply = self.database().await?.run_command(command).await.map_err(text)?;
        match reply.get_array("writeErrors") {
            Ok(errors) => Err(format!("{} updates failed: {errors:?}", errors.len())),
            Err(_) => Ok(()),
        }
    }
}

fn optional(value: Option<u32>) -> Bson {
    value.map_or(Bson::Null, |value| number(f64::from(value)))
}

fn players(game: &Game) -> Vec<Document> {
    let player = |(account, hero): &(Option<u32>, Option<u32>)| {
        doc! { "accountid": optional(*account), "heroid": optional(*hero) }
    };
    game.players.iter().map(player).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn keeps_the_password_out_of_errors() {
        for url in ["mongodb://user:secret@one:port/db", "secret", "mongodb://user:secret@"] {
            let error = Store::new(Some(url.to_owned())).game("1").await.unwrap_err();
            assert_eq!(error, "MONGO_URL is not usable");
        }
        assert_eq!(Store::new(None).game("1").await.unwrap_err(), "MONGO_URL not set");
    }
}
