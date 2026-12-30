use std::{env, process};

use dotabod_common::report;
use dotabod_vision::service::{self, Logger};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    // The health check of the container, which has no shell or curl.
    if env::args().nth(1).as_deref() == Some("health") {
        process::exit(i32::from(!service::healthy().await));
    }
    report::start();
    let code = match service::run().await {
        Ok(()) => 0,
        Err(error) => {
            Logger("src.api_server").error(error);
            1
        }
    };
    // Returning would wait for work that is still running on other threads.
    report::exit_after_reporting(code);
}
