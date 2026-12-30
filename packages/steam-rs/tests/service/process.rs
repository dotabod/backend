use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use dotabod_common::socket_client::SocketClient;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdout, Command};
use tokio::time::timeout;

use crate::fake::{self, look, until};
use crate::{node, Folder};

const CODE: &str = "Authentication.UpdateAuthSessionWithSteamGuardCode#1";

/// Reads until this text was printed.
async fn printed(output: &mut ChildStdout, text: &str) {
    let mut seen = String::new();
    let read = async {
        while !seen.contains(text) {
            seen.push(char::from(output.read_u8().await.unwrap()));
        }
    };
    if timeout(Duration::from_secs(20), read).await.is_err() {
        panic!("{text:?} was not printed: {seen}");
    }
}

/// The program itself, with a login that needs a code, its health check and a stop by Docker.
#[tokio::test]
async fn runs_from_the_first_login_to_the_stop() {
    let world = fake::Shared::default();
    look(&world).asks_for_code = true;
    let folder = Folder::create();
    let mut service = Command::new(env!("CARGO_BIN_EXE_dotabod-steam"))
        .current_dir(&folder.0)
        .env("DOTABOD_ENV", "production")
        .env("COMMIT_HASH", "abc123")
        .env("STEAM_API_URL", fake::start(&world).await)
        .env("STEAM_USER", "BotName|other")
        .env("STEAM_PASS", "hunter2|other")
        .env_remove("SENTRY_DSN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (mut input, mut output) = (service.stdin.take().unwrap(), service.stdout.take().unwrap());

    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../steam/healthcheck.sh");
    let is_healthy = async || {
        let mut check = Command::new("bash");
        let check = check.arg(&script).current_dir(&folder.0).stderr(Stdio::null());
        check.status().await.unwrap().success()
    };
    for code in ["WRONG\n", "RIGHT\n"] {
        printed(&mut output, "Steam Guard App Code: ").await;
        assert!(!is_healthy().await);
        input.write_all(code.as_bytes()).await.unwrap();
    }
    printed(&mut output, "Connected to dota game server").await;
    assert!(is_healthy().await);
    let (client, _events) = SocketClient::connect("ws://127.0.0.1:5035");
    let version = client.ask("getVersion", [], Duration::from_secs(5)).await.unwrap();
    assert_eq!(version, [json!("abc123")]);

    let process = service.id().unwrap().to_string();
    assert!(Command::new("kill").arg(process).status().await.unwrap().success());
    let stopped = timeout(Duration::from_secs(5), service.wait()).await.unwrap().unwrap();
    assert_eq!(stopped.code(), Some(0));
    until(&world, "the logoff", |world| world.count("706") == 1).await;
    let world = look(&world);
    let codes = world.named(CODE).map(|one| [&one.header, &one.body]);
    let codes: Vec<_> = codes.map(|one| one.map(|part| node::to_hex(part)).join(" ")).collect();
    assert_eq!(codes, node::frames("code")[CODE]);
    assert_eq!(world.most_open, 1);
}
