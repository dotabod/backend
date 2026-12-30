//! Polls and predictions in the shape that the overlay shows. Port of `transform-poll-data.ts`
//! and `transform-bet-data.ts`.

use dotabod_common::time;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// The name that dota and the overlay know an event by.
pub fn overlay_name(event: &str) -> Option<&'static str> {
    Some(match event {
        "channel.poll.begin" => "subscribeToChannelPollBeginEvents",
        "channel.poll.end" => "subscribeToChannelPollEndEvents",
        "channel.poll.progress" => "subscribeToChannelPollProgressEvents",
        "channel.prediction.begin" => "subscribeToChannelPredictionBeginEvents",
        "channel.prediction.end" => "subscribeToChannelPredictionEndEvents",
        "channel.prediction.lock" => "subscribeToChannelPredictionLockEvents",
        "channel.prediction.progress" => "subscribeToChannelPredictionProgressEvents",
        _ => return None,
    })
}

pub fn read(event: &str, data: &str) -> serde_json::Result<Value> {
    if event.starts_with("channel.poll.") {
        serde_json::to_value(Poll::from(serde_json::from_str::<TwitchPoll>(data)?))
    } else {
        serde_json::to_value(Bet::from(serde_json::from_str::<TwitchPrediction>(data)?))
    }
}

#[derive(Deserialize)]
struct TwitchPoll {
    title: String,
    choices: Vec<TwitchChoice>,
    ends_at: Option<String>,
    ended_at: Option<String>,
}

#[derive(Deserialize)]
struct TwitchChoice {
    title: String,
    /// Missing until someone votes.
    votes: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Poll {
    choices: Vec<Choice>,
    end_date: Option<String>,
    title: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Choice {
    title: String,
    total_votes: u64,
}

impl From<TwitchPoll> for Poll {
    fn from(poll: TwitchPoll) -> Self {
        let choices = poll.choices.into_iter();
        let choice = |it: TwitchChoice| Choice {
            title: it.title,
            total_votes: it.votes.unwrap_or_default(),
        };
        Self {
            choices: choices.map(choice).collect(),
            end_date: end_date(poll.ends_at.or(poll.ended_at)),
            title: poll.title,
        }
    }
}

#[derive(Deserialize)]
struct TwitchPrediction {
    title: String,
    outcomes: Option<Vec<TwitchOutcome>>,
    locks_at: Option<String>,
    locked_at: Option<String>,
    ended_at: Option<String>,
}

#[derive(Deserialize)]
struct TwitchOutcome {
    title: String,
    channel_points: Option<u64>,
    users: Option<u64>,
    /// The outer `None` means that Twitch did not mention it.
    #[serde(default, deserialize_with = "mentioned")]
    top_predictors: Option<Option<Vec<TwitchPredictor>>>,
}

#[derive(Deserialize)]
struct TwitchPredictor {
    user_name: String,
    channel_points_used: u64,
    /// `null` after a loss or refund.
    channel_points_won: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Bet {
    end_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcomes: Option<Vec<Outcome>>,
    title: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Outcome {
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_users: Option<Vec<TopUser>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total_users: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    total_votes: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TopUser {
    channel_points_used: u64,
    channel_points_won: Option<u64>,
    user_display_name: String,
}

impl From<TwitchPrediction> for Bet {
    fn from(bet: TwitchPrediction) -> Self {
        let outcomes = bet.outcomes.map(|all| all.into_iter().map(Outcome::from).collect());
        let end_date = end_date(bet.locks_at.or(bet.locked_at).or(bet.ended_at));
        Self { end_date, outcomes, title: bet.title }
    }
}

impl From<TwitchOutcome> for Outcome {
    fn from(outcome: TwitchOutcome) -> Self {
        // The totals are only right in events that also name the top users.
        let has_totals = outcome.top_predictors.is_some();
        let top_user = |it: TwitchPredictor| TopUser {
            channel_points_used: it.channel_points_used,
            channel_points_won: it.channel_points_won,
            user_display_name: it.user_name,
        };
        Self {
            title: outcome.title,
            top_users: outcome
                .top_predictors
                .flatten()
                .map(|users| users.into_iter().map(top_user).collect()),
            total_users: outcome.users.filter(|_| has_totals),
            total_votes: outcome.channel_points.filter(|_| has_totals),
        }
    }
}

fn mentioned<'de, D, T>(value: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(value).map(Some)
}

/// As a JavaScript date in JSON: empty without a time and `null` for an invalid one.
fn end_date(at: Option<String>) -> Option<String> {
    match at.filter(|at| !at.is_empty()) {
        Some(at) => time::parse(&at).map(time::iso),
        None => Some(String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `rust-chat-cases.test.ts` checks the same cases against Node.
    #[test]
    fn matches_node() {
        #[derive(Deserialize)]
        struct Cases {
            polls: Vec<Case>,
            predictions: Vec<Case>,
        }
        #[derive(Deserialize)]
        struct Case {
            data: Value,
            expected: Value,
        }
        let cases: Cases = serde_json::from_str(include_str!("../data/cases.json")).unwrap();
        let all =
            [("channel.poll.end", cases.polls), ("channel.prediction.end", cases.predictions)];
        for (event, cases) in all {
            for Case { data, expected } in cases {
                let result = read(event, &data.to_string()).unwrap();
                assert_eq!(result.to_string(), expected.to_string(), "{event} {data}");
            }
        }
    }
}
