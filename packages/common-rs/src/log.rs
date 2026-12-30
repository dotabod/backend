//! Log lines in the format of the Node services, so saved searches and alerts keep working.

use jiff::Timestamp;
use serde_json::Value;

use crate::{report, time};

pub fn info(message: &str, fields: Value) {
    write("info", message, &fields);
}

pub fn warn(message: &str, fields: Value) {
    write("warn", message, &fields);
}

/// Also reports it. Use a fixed message, because errors are grouped by it, and put what went
/// wrong into the field `error`.
pub fn error(message: &str, fields: Value) {
    write("error", message, &fields);
    report::error(message, &fields);
}

fn write(level: &str, message: &str, fields: &Value) {
    println!("{}", line(Timestamp::now(), level, message, fields));
}

fn line(at: Timestamp, level: &str, message: &str, fields: &Value) -> String {
    let at = time::iso(at);
    match fields.as_object().filter(|fields| !fields.is_empty()) {
        Some(_) => format!("[{at}] {level}: {message} {fields}"),
        None => format!("[{at}] {level}: {message}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_the_node_format() {
        let at = Timestamp::from_millisecond(1_798_623_566_705).unwrap();
        assert_eq!(
            line(at, "info", "[GSI] Ready", &json!({ "count": 2 })),
            r#"[2026-12-30T09:39:26.705Z] info: [GSI] Ready {"count":2}"#
        );
        assert_eq!(line(at, "warn", "Hi", &Value::Null), "[2026-12-30T09:39:26.705Z] warn: Hi");
    }
}
