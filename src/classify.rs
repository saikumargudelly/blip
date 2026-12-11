/// Pure Rust RGBA color representation (decoupled from UI frameworks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

/// Visual content classification for clipboard entries (zero external dependencies).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentBadge {
    Color(Rgba),
    Url,
    Json,
    Multiline(usize),
    Plain,
}

impl ContentBadge {
    pub fn label(self) -> &'static str {
        match self {
            Self::Color(_) => "Color",
            Self::Url => "URL",
            Self::Json => "JSON",
            Self::Multiline(_) => "Multiline",
            Self::Plain => "Plain Text",
        }
    }
}

/// Parses `#RGB`, `#RGBA`, `#RRGGBB`, or `#RRGGBBAA` hex color literals.
pub fn parse_hex_color(text: &str) -> Option<Rgba> {
    let hex = text.trim().strip_prefix('#')?;
    if !hex.is_ascii() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }

    let (r, g, b, a) = match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            (r, g, b, 255)
        }
        4 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            let a = u8::from_str_radix(&hex[3..4], 16).ok()? * 17;
            (r, g, b, a)
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            (r, g, b, 255)
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            (r, g, b, a)
        }
        _ => return None,
    };

    Some(Rgba(r, g, b, a))
}

/// Fast zero-dependency structural check for JSON objects (`{...}`) and arrays (`[...]`).
pub fn is_valid_json_structure(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    let valid_outer = (bytes[0] == b'{' && bytes[bytes.len() - 1] == b'}')
        || (bytes[0] == b'[' && bytes[bytes.len() - 1] == b']');
    if !valid_outer {
        return false;
    }

    let mut stack = [0u8; 64];
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;

    for (idx, &b) in bytes.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }

        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                if depth >= stack.len() {
                    return false;
                }
                stack[depth] = b;
                depth += 1;
            }
            b'}' => {
                if depth == 0 || stack[depth - 1] != b'{' {
                    return false;
                }
                depth -= 1;
            }
            b']' => {
                if depth == 0 || stack[depth - 1] != b'[' {
                    return false;
                }
                depth -= 1;
            }
            _ => {}
        }
        if depth == 0 && idx + 1 < bytes.len() {
            // Closed root container before the end of input.
            return false;
        }
    }

    !in_string && depth == 0
}

/// Classifies clipboard text into a `ContentBadge` without regex or external crates.
pub fn classify_content(text: &str) -> ContentBadge {
    if let Some(color) = parse_hex_color(text) {
        return ContentBadge::Color(color);
    }

    let trimmed = text.trim();
    if !trimmed.is_empty()
        && !trimmed.contains(char::is_whitespace)
        && (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
    {
        return ContentBadge::Url;
    }

    if is_valid_json_structure(trimmed) {
        return ContentBadge::Json;
    }

    if text.contains('\n') {
        let line_count = text.lines().count().max(1);
        return ContentBadge::Multiline(line_count);
    }

    ContentBadge::Plain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_hex_color_supports_short_and_full_formats_and_rejects_invalid() {
        assert_eq!(parse_hex_color(" #3B8 "), Some(Rgba(0x33, 0xBB, 0x88, 255)));
        assert_eq!(parse_hex_color("#3B8A"), Some(Rgba(0x33, 0xBB, 0x88, 0xAA)));
        assert_eq!(
            parse_hex_color("#1a2b3c"),
            Some(Rgba(0x1A, 0x2B, 0x3C, 255))
        );
        assert_eq!(
            parse_hex_color("#FF00807F"),
            Some(Rgba(0xFF, 0x00, 0x80, 0x7F))
        );

        assert_eq!(parse_hex_color("3B8"), None);
        assert_eq!(parse_hex_color("#12"), None);
        assert_eq!(parse_hex_color("#12345"), None);
        assert_eq!(parse_hex_color("#GGGGGG"), None);
        assert_eq!(parse_hex_color("#123456789"), None);
    }

    #[test]
    fn classify_content_identifies_url_json_multiline_and_plain() {
        assert_eq!(
            classify_content("https://github.com/saikumargudelly/blip"),
            ContentBadge::Url
        );
        assert_eq!(
            classify_content("http://localhost:8080/health"),
            ContentBadge::Url
        );
        assert_eq!(
            classify_content("https://example.com has spaces"),
            ContentBadge::Plain
        );

        assert_eq!(
            classify_content("{\"name\": \"blip\", \"items\": [1, 2]}"),
            ContentBadge::Json
        );
        assert_eq!(classify_content("[1, 2, 3]"), ContentBadge::Json);
        assert_eq!(classify_content("{unclosed"), ContentBadge::Plain);

        assert_eq!(
            classify_content("line one\nline two\nline three"),
            ContentBadge::Multiline(3)
        );
        assert_eq!(classify_content("hello world"), ContentBadge::Plain);
    }
}
