//! Times as JavaScript and the database write them.

use jiff::civil::DateTime;
use jiff::tz::Offset;
use jiff::Timestamp;

/// Formats like `toISOString`, such as `2026-12-30T09:39:26.705Z`.
pub fn iso(at: Timestamp) -> String {
    at.strftime("%Y-%m-%dT%H:%M:%S.%3fZ").to_string()
}

/// Reads a time or a day. Columns without a time zone hold UTC.
pub fn parse(text: &str) -> Option<Timestamp> {
    let without_zone = || Offset::UTC.to_timestamp(text.parse::<DateTime>().ok()?).ok();
    text.parse().ok().or_else(without_zone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_times_with_and_without_a_zone() {
        for text in
            ["2026-05-20T01:02:03.4Z", "2026-05-20T03:02:03.4+02:00", "2026-05-20T01:02:03.4"]
        {
            assert_eq!(parse(text).map(iso).as_deref(), Some("2026-05-20T01:02:03.400Z"), "{text}");
        }
        assert_eq!(parse("2026-05-20").map(iso).as_deref(), Some("2026-05-20T00:00:00.000Z"));
        assert_eq!(parse("yesterday"), None);
    }
}
