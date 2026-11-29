// SPDX-License-Identifier: GPL-3.0-or-later
//! Relaxed JSON for the settings file (CFG-04): `//` line comments and trailing commas.
//!
//! The input is rewritten into strict JSON for `serde_json`. Removed characters are replaced
//! with spaces, so line and column numbers in parse errors still match the user's file.

/// Turns relaxed JSON into strict JSON: blanks out `//` comments and trailing commas.
pub fn to_strict_json(input: &str) -> String {
    let mut out: Vec<char> = Vec::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut in_string = false;
    // Index in `out` of the last comma seen outside a string, while only whitespace or
    // comments have followed it.
    let mut pending_comma: Option<usize> = None;

    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(&next) = chars.get(i + 1) {
                    out.push(next);
                    i += 1;
                }
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if c == '/' && chars.get(i + 1) == Some(&'/') {
            // Blank the comment up to (not including) the end of the line.
            while i < chars.len() && chars[i] != '\n' && chars[i] != '\r' {
                out.push(' ');
                i += 1;
            }
            continue;
        }

        match c {
            '"' => {
                in_string = true;
                pending_comma = None;
            }
            ',' => pending_comma = Some(out.len()),
            '}' | ']' => {
                if let Some(pos) = pending_comma.take() {
                    out[pos] = ' ';
                }
            }
            c if c.is_whitespace() => {}
            _ => pending_comma = None,
        }
        out.push(c);
        i += 1;
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::to_strict_json;

    fn parses(s: &str) -> serde_json::Value {
        serde_json::from_str(&to_strict_json(s)).expect("should parse")
    }

    #[test]
    fn strict_json_is_unchanged() {
        let s = r#"{"a": 1, "b": [1, 2, 3], "c": "x"}"#;
        assert_eq!(to_strict_json(s), s);
    }

    #[test]
    fn line_comments_are_removed() {
        let v = parses("{\n  // a comment\n  \"a\": 1 // trailing\n}");
        assert_eq!(v["a"], 1);
    }

    #[test]
    fn trailing_commas_are_removed() {
        let v = parses("{\"a\": [1, 2, ], \"b\": 2,\n}");
        assert_eq!(v["a"][1], 2);
        assert_eq!(v["b"], 2);
    }

    #[test]
    fn trailing_comma_before_comment_is_removed() {
        let v = parses("{\"a\": 1, // last one\n}");
        assert_eq!(v["a"], 1);
    }

    #[test]
    fn slashes_and_commas_inside_strings_are_kept() {
        let v = parses(r#"{"path": "C:\\a//b", "url": "http://x/,]", "q": "say \"hi\" // no"}"#);
        assert_eq!(v["path"], "C:\\a//b");
        assert_eq!(v["url"], "http://x/,]");
        assert_eq!(v["q"], "say \"hi\" // no");
    }

    #[test]
    fn error_positions_still_match_the_original() {
        let original = "{\n  // c\n  \"a\": 1,\n  \"b\": \n}";
        let err = serde_json::from_str::<serde_json::Value>(&to_strict_json(original)).unwrap_err();
        assert_eq!(err.line(), 5);
    }
}
