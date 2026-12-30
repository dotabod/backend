//! Times in the format of JavaScript and the database.

use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use jiff::Timestamp;

/// Like `toISOString()`.
pub fn iso(at: Timestamp) -> String {
    at.strftime("%Y-%m-%dT%H:%M:%S.%3fZ").to_string()
}

/// Reads a time or a day. Columns without a time zone hold UTC.
pub fn parse(text: &str) -> Option<Timestamp> {
    text.parse().ok().or_else(|| {
        let local: DateTime = text.parse().ok()?;
        Some(local.to_zoned(TimeZone::UTC).ok()?.timestamp())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_every_format_the_database_sends() {
        for text in [
            "2026-10-19T22:15:02.432Z",
            "2026-10-19T22:15:02.432+00:00",
            "2026-10-19T22:15:02.432",
            "2026-10-19 22:15:02.432",
        ] {
            assert_eq!(parse(text).map(iso).as_deref(), Some("2026-10-19T22:15:02.432Z"), "{text}");
        }
        assert_eq!(parse("2026-10-19").map(iso).as_deref(), Some("2026-10-19T00:00:00.000Z"));
        assert_eq!(parse("soon"), None);
    }
}
