//! Log lines in the format of the Python service, and error reports for those of level ERROR.

use std::sync::LazyLock;

use dotabod_common::report;
use jiff::Zoned;

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Level {
    Debug,
    Info,
    Warning,
    Error,
}

static MINIMUM: LazyLock<Level> = LazyLock::new(|| {
    let level = std::env::var("LOG_LEVEL").unwrap_or_default().to_uppercase();
    match level.as_str() {
        "DEBUG" => Level::Debug,
        "WARNING" | "WARN" => Level::Warning,
        "ERROR" | "CRITICAL" => Level::Error,
        _ => Level::Info,
    }
});

fn write(level: Level, logger: &str, message: &str) {
    if level < *MINIMUM {
        return;
    }
    let name = match level {
        Level::Debug => "DEBUG",
        Level::Info => "INFO",
        Level::Warning => "WARNING",
        Level::Error => "ERROR",
    };
    let now = Zoned::now();
    let millis = now.millisecond();
    let time = now.strftime("%Y-%m-%d %H:%M:%S");
    eprintln!("{time},{millis:03} - {logger} - {name} - {message}");
}

/// The logger of a message is the name of the Python module that logs it, which also groups
/// the error reports.
#[derive(Clone, Copy)]
pub struct Logger(pub &'static str);

impl Logger {
    pub fn info(self, message: impl AsRef<str>) {
        write(Level::Info, self.0, message.as_ref());
    }

    pub fn warning(self, message: impl AsRef<str>) {
        write(Level::Warning, self.0, message.as_ref());
    }

    pub fn error(self, message: impl AsRef<str>) {
        write(Level::Error, self.0, message.as_ref());
        report::grouped("clip-processor", self.0, message.as_ref());
    }
}
