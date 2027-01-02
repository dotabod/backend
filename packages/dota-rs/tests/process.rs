//! Starts the real program with nothing but its environment.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

const PORT: &str = "127.0.0.1:5120";

/// Every other service is unreachable, as after a restart of the whole host.
fn start() -> Child {
    let locales = concat!(env!("CARGO_MANIFEST_DIR"), "/../dota");
    Command::new(env!("CARGO_BIN_EXE_dotabod-dota"))
        .current_dir(locales)
        .env_clear()
        .envs([
            ("DB_URL", "http://127.0.0.1:1"),
            ("DB_SECRET", "secret"),
            ("DOTA_PATCH_URL", "http://127.0.0.1:1"),
            ("DOTABOD_ENV", "development"),
            ("HOST_REDIS", "127.0.0.1"),
            ("HOST_STEAM", "127.0.0.1"),
            ("HOST_TWITCH_CHAT", "127.0.0.1"),
            ("HOST_TWITCH_EVENTS", "127.0.0.1"),
            ("MONGO_URL", "mongodb://127.0.0.1:1"),
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
}

fn ask_health() -> Option<String> {
    let mut connection = TcpStream::connect(PORT).ok()?;
    connection.write_all(b"GET / HTTP/1.1\r\nhost: a\r\nconnection: close\r\n\r\n").ok()?;
    let mut reply = String::new();
    connection.read_to_string(&mut reply).ok()?;
    Some(reply)
}

/// One test, because the port is fixed.
#[test]
fn starts_without_the_other_services_and_stops_when_asked() {
    let mut service = start();
    let deadline = Instant::now() + Duration::from_secs(30);
    let reply = loop {
        if let Some(reply) = ask_health() {
            break reply;
        }
        assert!(service.try_wait().unwrap().is_none(), "the service ended");
        assert!(Instant::now() < deadline, "the port stayed closed");
        sleep(Duration::from_millis(20));
    };
    assert!(reply.ends_with(r#"{"status":"ok"}"#), "{reply}");

    // A second one must not run beside the first.
    let second = start().wait_with_output().unwrap();
    assert_eq!(second.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&second.stdout).contains("Unhandled error occurred. Exiting...")
    );

    let stopped = Command::new("kill").arg(service.id().to_string()).status().unwrap();
    assert!(stopped.success());
    assert_eq!(service.wait().unwrap().code(), Some(0));
    let log = BufReader::new(service.stdout.take().unwrap());
    let lines: Vec<String> = log.lines().map(Result::unwrap).collect();
    let position = |text: &str| {
        lines.iter().position(|line| line.contains(text)).unwrap_or_else(|| panic!("no {text}"))
    };
    let blocked = position("invalidTokens hydrate skipped: redis not ready");
    assert!(position("REDIS CONNECT ERR") < blocked);
    assert!(blocked < position("[GSI] Dota 2 GSI listening on *:5120"));
    assert!(TcpListener::bind(PORT).is_ok(), "the port is free again");
}
