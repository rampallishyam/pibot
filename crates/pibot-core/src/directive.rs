//! Tiny in-band protocol so agents can message each other without a custom tool.
//!
//! ```text
//! [[pibot:message to=reviewer]]
//! please look at the parser
//! [[/pibot]]
//!
//! [[pibot:handoff to=reviewer title="Check edge cases"]]
//! focus on empty input
//! [[/pibot]]
//!
//! [[pibot:share to=reviewer path=src/main.rs]]
//! ```

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Directive {
    Message {
        to: String,
        body: String,
    },
    Handoff {
        to: String,
        title: String,
        body: String,
    },
    Share {
        to: String,
        path: String,
    },
}

pub fn parse_directives(text: &str) -> Vec<Directive> {
    let mut out = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        if let Some(attrs) = line
            .strip_prefix("[[pibot:share ")
            .and_then(|rest| rest.strip_suffix("]]"))
        {
            let map = parse_attrs(attrs);
            if let (Some(to), Some(path)) = (map.get("to").cloned(), map.get("path").cloned()) {
                out.push(Directive::Share { to, path });
            }
            i += 1;
            continue;
        }
        if let Some((kind, attrs)) = block_header(line) {
            if let Some(end) = lines
                .iter()
                .skip(i + 1)
                .position(|l| l.trim() == "[[/pibot]]")
            {
                let body = lines[i + 1..i + 1 + end].join("\n");
                let map = parse_attrs(attrs);
                if let Some(to) = map.get("to").cloned() {
                    match kind {
                        "message" => out.push(Directive::Message { to, body }),
                        "handoff" => {
                            let title = map
                                .get("title")
                                .cloned()
                                .filter(|t| !t.is_empty())
                                .unwrap_or_else(|| "handoff".into());
                            out.push(Directive::Handoff { to, title, body });
                        }
                        _ => {}
                    }
                }
                i = i + 1 + end + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn block_header(line: &str) -> Option<(&'static str, &str)> {
    for kind in ["message", "handoff"] {
        let prefix = format!("[[pibot:{kind} ");
        if let Some(rest) = line.strip_prefix(&prefix) {
            if let Some(attrs) = rest.strip_suffix("]]") {
                return Some((kind, attrs));
            }
        }
    }
    None
}

fn parse_attrs(input: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut rest = input.trim();
    while !rest.is_empty() {
        let Some((key, after_eq)) = rest.split_once('=') else {
            break;
        };
        let key = key.trim();
        if key.is_empty() {
            break;
        }
        let after_eq = after_eq.trim_start();
        if let Some(quoted) = after_eq.strip_prefix('"') {
            let Some(end) = quoted.find('"') else {
                break;
            };
            out.insert(key.to_string(), quoted[..end].to_string());
            rest = quoted[end + 1..].trim_start();
        } else {
            let (value, next) = match after_eq.split_once(char::is_whitespace) {
                Some((value, next)) => (value, next.trim_start()),
                None => (after_eq, ""),
            };
            if value.is_empty() {
                break;
            }
            out.insert(key.to_string(), value.to_string());
            rest = next;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_message_handoff_and_share() {
        let text = r#"
working on it
[[pibot:share to=reviewer path=src/main.rs]]
[[pibot:message to=reviewer]]
please look
[[/pibot]]
[[pibot:handoff to=reviewer title="Check the parser"]]
focus on edge cases
[[/pibot]]
"#;
        let got = parse_directives(text);
        assert_eq!(
            got,
            vec![
                Directive::Share {
                    to: "reviewer".into(),
                    path: "src/main.rs".into(),
                },
                Directive::Message {
                    to: "reviewer".into(),
                    body: "please look".into(),
                },
                Directive::Handoff {
                    to: "reviewer".into(),
                    title: "Check the parser".into(),
                    body: "focus on edge cases".into(),
                },
            ]
        );
    }

    #[test]
    fn unclosed_block_is_ignored() {
        let text = "[[pibot:message to=reviewer]]\nhello\n";
        assert!(parse_directives(text).is_empty());
    }
}
