//! Where rosters come from besides the packet: stored games in MongoDB and clips read by Vision.

use std::time::Duration;

use dotabod_common::{log, mongo};
use reqwest::{Response, StatusCode};
use serde_json::{json, Value};
use tokio::time::sleep;

use crate::app::App;
use crate::channel::View;
use crate::config::Vision;
use crate::packet::Object;
use crate::roster::{resolve, Lookup, Roster};

const VISION_TIMEOUT: Duration = Duration::from_secs(30);
/// The proxy answers 502 to 504 for a moment while Vision restarts.
const GATEWAY_RETRY: Duration = Duration::from_secs(1);

impl App {
    /// Who is in the match of the latest packet. Fails if MongoDB does not answer.
    pub async fn roster(&self, view: &View) -> Result<Roster, mongo::Error> {
        match &view.packet {
            Some(packet) => resolve(packet, self).await,
            None => resolve(&Object::new(), self).await,
        }
    }
}

impl Lookup for App {
    type Error = mongo::Error;

    async fn game(&self, match_id: &str) -> Result<Option<Value>, mongo::Error> {
        self.mongo.find_one("delayedGames", json!({ "match.match_id": match_id })).await
    }

    async fn vision(&self, match_id: &str) -> Option<Value> {
        let vision = self.config.vision.as_ref()?;
        match ask_vision(&self.http, vision, match_id).await {
            Ok(response) if response.status().is_success() => match response.json().await {
                Ok(answer) => Some(answer),
                Err(error) => {
                    let error = error.without_url().to_string();
                    let fields = json!({ "error": error, "matchId": match_id });
                    log::error("Vision API lookup failed", fields);
                    None
                }
            },
            Ok(response) => {
                if response.status().is_server_error() {
                    let status = response.status().as_u16();
                    let fields = json!({ "matchId": match_id, "status": status });
                    log::error("Vision API request failed", fields);
                }
                None
            }
            Err(error) => {
                let fields =
                    json!({ "error": error.without_url().to_string(), "matchId": match_id });
                log::error("Vision API lookup failed", fields);
                None
            }
        }
    }
}

async fn ask_vision(
    http: &reqwest::Client,
    vision: &Vision,
    match_id: &str,
) -> reqwest::Result<Response> {
    let request = || {
        http.get(format!("{}/match/{match_id}", vision.url))
            .header("X-API-Key", &vision.key)
            .timeout(VISION_TIMEOUT)
            .send()
    };
    let response = request().await?;
    let is_gateway_error = matches!(
        response.status(),
        StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT
    );
    if !is_gateway_error {
        return Ok(response);
    }
    drop(response);
    sleep(GATEWAY_RETRY).await;
    request().await
}
