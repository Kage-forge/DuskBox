/// Parses a leading parenthesized positive unread count from a page title.
///
/// Examples:
/// - `"(3) Messenger"` -> `Some(3)`
/// - `"(20+) Facebook"` -> `Some(20)`
/// - `"(0) Messenger"` -> `None`
/// - `"Messenger"` -> `None`
#[must_use]
pub fn parse_unread_count(title: &str) -> Option<u32> {
    let trimmed = title.trim_start();
    let rest = trimmed.strip_prefix('(')?;
    let close_idx = rest.find(')')?;
    let inner = &rest[..close_idx];

    // Support capped counts such as "(20+) Messenger".
    let digits = inner.strip_suffix('+').unwrap_or(inner);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }

    digits.parse::<u32>().ok().filter(|&count| count > 0)
}

/// Returns `true` when the page title indicates one or more unread messages.
#[must_use]
pub fn has_unread(title: &str) -> bool {
    parse_unread_count(title).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_unread_counts_from_messenger_and_facebook_titles() {
        assert_eq!(parse_unread_count("(1) Messenger"), Some(1));
        assert!(has_unread("(1) Messenger"));

        assert_eq!(parse_unread_count("(3) Messenger"), Some(3));
        assert!(has_unread("(3) Messenger"));

        assert_eq!(parse_unread_count("(12) Facebook"), Some(12));
        assert!(has_unread("(12) Facebook"));

        assert_eq!(parse_unread_count("(20+) Messenger"), Some(20));
        assert!(has_unread("(20+) Messenger"));

        assert_eq!(parse_unread_count("(20+) Facebook"), Some(20));
        assert!(has_unread("(20+) Facebook"));
    }

    #[test]
    fn returns_none_and_false_when_no_unread_messages() {
        for title in [
            "(0) Messenger",
            "(0+) Messenger",
            "Messenger",
            "Facebook - log in or sign up",
            "",
            "() Messenger",
            "(+) Messenger",
            "(abc) Messenger",
            "(-2) Messenger",
            "(+3) Messenger",
            "Messenger (3)",
            "(12 Messenger",
        ] {
            assert_eq!(
                parse_unread_count(title),
                None,
                "expected None for title {title:?}"
            );
            assert!(!has_unread(title), "expected false for title {title:?}");
        }
    }

    #[test]
    fn handles_leading_whitespace_and_u32_overflow_safely() {
        assert_eq!(parse_unread_count("  (4) Messenger"), Some(4));
        assert_eq!(parse_unread_count("(4294967295) Messenger"), Some(u32::MAX));
        assert_eq!(parse_unread_count("(4294967296) Messenger"), None);
        assert_eq!(
            parse_unread_count("(99999999999999999999999) Messenger"),
            None
        );
        assert_eq!(parse_unread_count("(20++) Messenger"), None);
        assert_eq!(parse_unread_count("( 3 ) Messenger"), None);
        assert_eq!(parse_unread_count("DuskBox — Offline"), None);
        assert!(!has_unread("DuskBox — Offline"));
    }
}
