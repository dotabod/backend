//! Answers about the services themselves. Port of `version-handler.ts` and `count.ts`.

use std::time::Duration;

use dotabod_common::socket_client::SocketClient;
use serde_json::json;

use super::answers::Ask;

const TIMEOUT: Duration = Duration::from_secs(2);
const NAMES: [&str; 4] = ["dota", "steam", "twitch-chat", "twitch-events"];

/// The commit another service runs. `None` if it does not say.
pub async fn version_of(service: &SocketClient) -> Option<String> {
    if !service.is_connected() {
        return None;
    }
    let answer = service.ask("getVersion", [], TIMEOUT).await.ok()?;
    answer.first()?.as_str().map(str::to_owned)
}

/// `versions` are in the order of `NAMES`.
pub fn versions(ask: &Ask<'_>, versions: [Option<String>; 4]) -> String {
    let Some(first) = versions.iter().flatten().next() else {
        return ask.t("version.unknown", json!({ "url": "github.com/dotabod/backend" }));
    };
    let options = if versions.iter().all(|version| version.as_ref() == Some(first)) {
        let url = format!("github.com/dotabod/backend/compare/{first}...master");
        json!({ "url": url, "version": first })
    } else {
        let list: Vec<_> = NAMES
            .iter()
            .zip(&versions)
            .map(|(name, version)| format!("{name}:{}", version.as_deref().unwrap_or("?")))
            .collect();
        let url = "github.com/dotabod/backend/commits/master";
        json!({ "url": url, "version": list.join(", ") })
    };
    ask.t("version.commit", options)
}

/// How many streamers send packets and how many overlays are open.
pub fn connections(ask: &Ask<'_>, streamers: usize, overlays: usize) -> String {
    let count = |key: &str, count: usize| ask.t(key, json!({ "count": count }));
    format!("{} · {}", count("connections.gsi", streamers), count("connections.overlay", overlays))
}

#[cfg(test)]
mod tests {
    use super::super::current::Current;
    use super::super::testing::{english, pro};
    use super::*;
    use crate::roster::Roster;

    fn with_ask(check: impl Fn(&Ask<'_>)) {
        check(&Ask {
            i18n: &english(),
            streamer: &pro(&[]),
            current: Current { packet: None, fresh: true, is_dev: false },
            roster: &Roster::default(),
            used: "version",
            args: &[],
            multi_account: false,
        });
    }

    #[test]
    fn compares_the_versions_of_the_services() {
        let text = |version: &str| Some(version.to_owned());
        with_ask(|ask| {
            assert_eq!(
                versions(ask, [text("aaa"), text("aaa"), text("aaa"), text("aaa")]),
                "Server running version aaa, here's what's missing compared to the latest version: \
                 github.com/dotabod/backend/compare/aaa...master"
            );
            assert_eq!(
                versions(ask, [text("aaa"), text("bbb"), None, text("aaa")]),
                "Server running version dota:aaa, steam:bbb, twitch-chat:?, twitch-events:aaa, \
                 here's what's missing compared to the latest version: \
                 github.com/dotabod/backend/commits/master"
            );
            assert_eq!(
                versions(ask, [None, None, None, None]),
                "Couldn't find the last git commit, here's the repo github.com/dotabod/backend"
            );
        });
    }

    #[test]
    fn counts_connections() {
        with_ask(|ask| {
            assert_eq!(
                connections(ask, 1, 0),
                "1 streamer connected to Dotabod GSI · No one connected to the overlay right now"
            );
        });
    }

    #[tokio::test]
    async fn does_not_ask_a_service_that_is_away() {
        let (service, _events) = SocketClient::connect("ws://127.0.0.1:1");
        assert_eq!(version_of(&service).await, None);
    }
}
