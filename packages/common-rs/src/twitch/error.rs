use std::fmt;

/// Safe to log and to report: it holds no tokens, addresses or IDs.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// Twitch refused the request. The message is empty if Twitch gave none.
    Refused { status: u16, message: String },
    /// The channel is offline. Only for stream markers and clips.
    StreamNotLive,
    /// The channel already runs a prediction. Only for creating one.
    PredictionActive,
    /// Twitch just rejected the user's refresh token, such as with "Invalid refresh token". The
    /// account is already marked with `requires_refresh`.
    RefreshRejected { status: u16, message: String },
    /// The refresh token was rejected earlier and no new tokens have been loaded since.
    SignInRequired,
    /// The database has no tokens for the user, or did not answer.
    NoTokens,
    /// The user never granted this scope, so nothing was sent.
    MissingScope(&'static str),
    /// Twitch could not be reached, or the connection broke or timed out.
    Network(String),
    /// Twitch accepted the request to this endpoint, but its answer makes no sense.
    Unreadable(&'static str),
}

impl Error {
    /// The HTTP status, if Twitch refused the request or the refresh token.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Refused { status, .. } | Self::RefreshRejected { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// What Twitch wrote about it, or an empty text.
    pub fn message(&self) -> &str {
        match self {
            Self::Refused { message, .. } | Self::RefreshRejected { message, .. } => message,
            _ => "",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused { status, message } => {
                write!(formatter, "Twitch answered with status {status}: {message}")
            }
            Self::StreamNotLive => formatter.write_str("the stream is not live"),
            Self::PredictionActive => formatter.write_str("a prediction is already active"),
            Self::RefreshRejected { status, message } => {
                write!(
                    formatter,
                    "Twitch rejected the refresh token with status {status}: {message}"
                )
            }
            Self::SignInRequired => formatter.write_str("the user has to sign in again"),
            Self::NoTokens => formatter.write_str("no tokens found for the user"),
            Self::MissingScope(scope) => write!(formatter, "the user did not grant {scope}"),
            Self::Network(reason) => write!(formatter, "could not reach Twitch: {reason}"),
            Self::Unreadable(path) => write!(formatter, "unexpected answer from Twitch to {path}"),
        }
    }
}

impl std::error::Error for Error {}
