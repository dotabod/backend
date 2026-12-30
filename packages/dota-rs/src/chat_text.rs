//! Fits answers into Twitch's message limit. Port of `chat-replies.ts`.

/// Twitch allows 500. The other two are for the mark that lets the same text be sent twice.
const LIMIT: usize = 500 - 2;

/// Twitch counts characters like JavaScript does.
fn fits(text: &str) -> bool {
    text.encode_utf16().count() <= LIMIT
}

/// Shortens `part` until the whole line, as made by `format`, fits.
pub fn fit(part: &str, format: impl Fn(&str) -> String) -> String {
    if fits(&format(part)) {
        return part.to_owned();
    }
    let cut = |length: usize| part.chars().take(length).chain(['…']).collect::<String>();
    let (mut left, mut right) = (0, part.chars().count() + 1);
    while left < right {
        let middle = left.midpoint(right);
        if fits(&format(&cut(middle))) {
            left = middle + 1;
        } else {
            right = middle;
        }
    }
    left.checked_sub(1).map(cut).unwrap_or_default()
}

/// Joins the parts into as few lines as possible, without breaking a part that fits by itself.
pub fn split(parts: &[String], separator: &str, format: impl Fn(&str) -> String) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for part in parts {
        let longer =
            if current.is_empty() { part.clone() } else { format!("{current}{separator}{part}") };
        if fits(&format(&longer)) {
            current = longer;
            continue;
        }
        if !current.is_empty() {
            lines.push(format(&current));
        }
        current = fit(part, &format);
    }
    if !current.is_empty() {
        lines.push(format(&current));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_only_what_is_too_long() {
        let line = |name: &str| format!("{name} 1L");
        assert_eq!(fit("Lina", line), "Lina");
        assert_eq!(line(&fit(&"x".repeat(600), line)), format!("{}… 1L", "x".repeat(494)));
        // Each of these counts twice.
        let short = line(&fit(&"😀".repeat(300), line));
        assert_eq!(short.encode_utf16().count(), 498);
        assert_eq!(fit("Lina", |name| format!("{name}{}", "x".repeat(498))), "");
    }

    #[test]
    fn keeps_parts_whole() {
        let parts = ["a".repeat(300), "b".repeat(197), "c".to_owned()];
        let lines = split(&parts, "|", str::to_owned);
        assert_eq!(lines, [format!("{}|{}", parts[0], parts[1]), "c".to_owned()]);
        assert!(split(&[], "|", str::to_owned).is_empty());
    }
}
