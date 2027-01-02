//! Runs this test program again as a process that crashes.

use std::env;
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

use axum::body::Bytes;
use axum::Router;
use dotabod_common::report;
use tokio::net::TcpListener;

/// Only does something in the second process.
#[test]
fn crash() {
    if env::var("CRASH").is_err() {
        return;
    }
    report::start();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        // Without the hook, a panic in a task would go unnoticed.
        tokio::spawn(async { panic!("lost cm3x9k2p10000abcd1234efgh") });
        tokio::time::sleep(Duration::from_secs(20)).await;
    });
}

#[tokio::test]
async fn a_panic_in_a_task_is_reported_and_ends_the_process() {
    let (reported, reports) = mpsc::channel();
    let app = Router::new().fallback(move |body: Bytes| async move {
        reported.send(String::from_utf8(body.to_vec()).unwrap()).unwrap();
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dsn = format!("http://public@{}/1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let mut command = Command::new(env::current_exe().unwrap());
    command.args(["--exact", "crash", "--nocapture"]);
    command.env("CRASH", "1").env("SENTRY_DSN", dsn).env("SERVICE_CONTEXT", "packages/steam");
    let output = tokio::task::spawn_blocking(move || command.output().unwrap()).await.unwrap();
    assert_eq!(output.status.code(), Some(1));
    let log = String::from_utf8(output.stdout).unwrap();
    assert!(log.contains(" error: Unhandled error occurred. Exiting... {\"error\":\"lost cm3x"));

    let report = reports.try_recv().unwrap();
    assert!(report.contains(r#""error":"lost <id>""#) && report.contains(r#""service":"steam""#));
    assert!(report.contains(r#""location":"packages/common-rs/tests/crash.rs"#));
}
