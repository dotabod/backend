//! Reacts to what the other services send. Port of `ws.ts` and part of `twitch/index.ts`.

use std::sync::Arc;

use dotabod_common::log;
use dotabod_common::socket_client::Incoming;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::accounts::Who;
use crate::app::App;
use crate::channel::Channel;
use crate::commands::run::Commands;
use crate::commands::song::Moderator;

pub fn listen<M: Moderator + Send + 'static>(
    app: &Arc<App>,
    commands: Arc<Commands<M>>,
    mut steam: UnboundedReceiver<Incoming>,
    mut chat: UnboundedReceiver<Incoming>,
    mut events: UnboundedReceiver<Incoming>,
    mut matches: UnboundedReceiver<Arc<Channel>>,
) {
    let automatic = Arc::clone(&commands);
    tokio::spawn(async move {
        while let Some(channel) = matches.recv().await {
            let commands = Arc::clone(&automatic);
            tokio::spawn(async move { commands.run_automatic(&channel).await });
        }
    });
    let app_for_steam = Arc::clone(app);
    tokio::spawn(async move {
        while let Some(incoming) = steam.recv().await {
            match incoming {
                Incoming::Connected => connected("steamSocket steam"),
                Incoming::Event { name, args } if name == "saveHeroesForMatchId" => {
                    let field = |key| args.first().and_then(|data| data[key].as_str());
                    if let (Some(token), Some(match_id)) = (field("token"), field("matchId")) {
                        app_for_steam.roster_stored(token, match_id).await;
                    }
                }
                _ => {}
            }
        }
    });
    let app_for_chat = Arc::clone(app);
    tokio::spawn(async move {
        while let Some(incoming) = chat.recv().await {
            match incoming {
                Incoming::Connected => connected("dotabod chat"),
                Incoming::Disconnected => {
                    log::warn("Disconnected from dotabod chat server", json!({}));
                }
                Incoming::Event { name, args } if name == "event" => {
                    forward_poll(&app_for_chat, &args);
                }
                Incoming::Event { name, args } if name == "msg" => {
                    let commands = Arc::clone(&commands);
                    // A slow command must not hold up the chat of other channels.
                    tokio::spawn(async move { commands.message(args).await });
                }
                Incoming::Event { .. } => {}
            }
        }
    });
    tokio::spawn(async move {
        while let Some(incoming) = events.recv().await {
            if incoming == Incoming::Connected {
                connected("dotabod twitch-events");
            }
        }
    });
}

fn connected(server: &str) {
    log::info(&format!("We alive on {server} server!"), json!({}));
}

/// Shows a poll or prediction of a loaded streamer on their overlay.
fn forward_poll(app: &App, args: &[Value]) {
    let [Value::String(name), Value::String(twitch_id), data, ..] = args else {
        return;
    };
    let Some(channel) = app.channels.get(Who::TwitchId(twitch_id)) else {
        return;
    };
    if channel.view().streamer.is_on("livePolls") {
        app.overlays.send(&channel.token, "channelPollOrBet", &(data, name));
    }
}
