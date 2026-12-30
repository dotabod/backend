//! What the service logs.

use std::env;
use std::process::Command;

/// Runs another test of this program again and returns its output.
fn log_of(test: &str) -> String {
    let mut command = Command::new(env::current_exe().unwrap());
    let output = command.args(["--exact", test, "--nocapture"]).output().unwrap();
    let log = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success() && log.contains("1 passed"), "{log}");
    log
}

#[test]
fn explains_failed_replies_without_quoting_them() {
    let log = log_of("replies::retries_only_a_duplicate_and_only_once");
    let reasons =
        ["msg_duplicate", "msg_rejected", "rate_limited", "send_error", "invalid_response"];
    for reason in reasons {
        assert!(log.contains(&format!(r#""reason":"{reason}""#)), "{reason}");
    }
    assert!(log.contains(r#"error: Twitch chat delivery failed {"attempts":1,"#));
    // The reply, and what Twitch says about it.
    assert!(!log.contains("hello") && !log.contains("private"), "{log}");
}

/// Every release of the events service interrupts the connection for a moment.
#[test]
fn reports_only_a_long_outage_and_only_once() {
    let reports = |test: &str| {
        let report = "error: [TWITCHCHAT] Failed to connect to twitch-events service";
        log_of(test).matches(report).count()
    };
    assert_eq!(reports("session::starts_as_soon_as_the_events_service_is_up"), 0);
    assert_eq!(reports("session::outlasts_a_long_outage_of_the_events_service"), 1);
}
