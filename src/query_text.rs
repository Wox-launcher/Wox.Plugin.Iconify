//! Parsing of the text typed after the `icon` keyword.

const COMMON_COLORS: &[&str] = &[
    "red", "green", "blue", "black", "white", "yellow", "orange", "purple", "gray", "grey",
];

fn is_hex_color(token: &str) -> bool {
    let Some(digits) = token.strip_prefix('#') else {
        return false;
    };
    matches!(digits.len(), 3 | 6) && digits.chars().all(|c| c.is_ascii_hexdigit())
}

/// Splits a trailing hex color or common CSS color name off the icon search text.
pub fn parse_query(query: &str) -> (String, Option<String>) {
    // A hex color must be separated from the search text by whitespace and end the query.
    let token_start = query
        .rfind(|c: char| c.is_whitespace())
        .map(|i| i + query[i..].chars().next().map_or(1, |c| c.len_utf8()));
    if let Some(start) = token_start {
        let token = &query[start..];
        if is_hex_color(token) {
            let before = query[..start].trim_end();
            return (before.trim().to_string(), Some(token.to_string()));
        }
    }

    let parts: Vec<&str> = query.split_whitespace().collect();
    if parts.len() > 1 {
        let last = parts[parts.len() - 1].to_lowercase();
        if COMMON_COLORS.contains(&last.as_str()) {
            return (parts[..parts.len() - 1].join(" "), Some(last));
        }
    }
    (query.trim().to_string(), None)
}

/// Escapes LIKE wildcards; queries use `ESCAPE '\'`.
pub fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconQuery {
    pub text: String,
    pub tokens: Vec<String>,
    pub prefix: String,
    pub name: String,
}

/// Parses `dog`, `dog side` or `mdi:dog` into a local catalog query.
pub fn parse_icon_query(term: &str) -> Option<IconQuery> {
    let text = term.trim().to_lowercase();
    if text.is_empty() {
        return None;
    }
    if let Some((prefix, name)) = text.split_once(':') {
        let (prefix, name) = (prefix.trim(), name.trim());
        if !prefix.is_empty() {
            return Some(IconQuery {
                text: if name.is_empty() { prefix } else { name }.to_string(),
                tokens: if name.is_empty() {
                    Vec::new()
                } else {
                    vec![name.to_string()]
                },
                prefix: prefix.to_string(),
                name: name.to_string(),
            });
        }
    }
    let tokens: Vec<String> = text.split_whitespace().map(str::to_string).collect();
    if tokens.is_empty() {
        return None;
    }
    Some(IconQuery {
        text,
        tokens,
        prefix: String::new(),
        name: String::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_trailing_hex_and_named_colors() {
        assert_eq!(parse_query("dog #ff0000"), ("dog".to_string(), Some("#ff0000".to_string())));
        assert_eq!(parse_query("dog   #fff"), ("dog".to_string(), Some("#fff".to_string())));
        assert_eq!(parse_query("mdi:home Red"), ("mdi:home".to_string(), Some("red".to_string())));
        assert_eq!(parse_query("big dog blue"), ("big dog".to_string(), Some("blue".to_string())));
    }

    #[test]
    fn keeps_text_that_only_looks_like_a_color() {
        // The color must follow whitespace, have 3 or 6 digits, and end the query.
        assert_eq!(parse_query("#fff"), ("#fff".to_string(), None));
        assert_eq!(parse_query("dog #ffff"), ("dog #ffff".to_string(), None));
        assert_eq!(parse_query("dog #fff "), ("dog #fff".to_string(), None));
        assert_eq!(parse_query("blue"), ("blue".to_string(), None));
        assert_eq!(parse_query("  cat  "), ("cat".to_string(), None));
    }

    #[test]
    fn parses_prefix_and_token_queries() {
        let query = parse_icon_query("MDI:Home").unwrap();
        assert_eq!((query.prefix.as_str(), query.name.as_str()), ("mdi", "home"));
        assert_eq!(query.tokens, vec!["home"]);
        let prefix_only = parse_icon_query("mdi:").unwrap();
        assert_eq!(prefix_only.text, "mdi");
        assert!(prefix_only.tokens.is_empty());
        let tokens = parse_icon_query("Dog  Side").unwrap();
        assert_eq!(tokens.tokens, vec!["dog", "side"]);
        assert!(tokens.prefix.is_empty());
        assert!(parse_icon_query("  ").is_none());
        // A leading colon is not a prefix, so it falls back to tokens.
        assert_eq!(parse_icon_query(":x").unwrap().tokens, vec![":x"]);
    }

    #[test]
    fn escapes_like_wildcards() {
        assert_eq!(escape_like("a_b%c\\d"), "a\\_b\\%c\\\\d");
    }
}
