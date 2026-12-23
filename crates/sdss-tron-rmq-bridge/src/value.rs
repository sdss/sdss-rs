//! JSON messages from CLU actors, and their conversion to keywords in the Tron format.
//!
//! The format is the one written by `LegacyActor` in CLU, so that the output of an actor
//! does not change for the legacy actors when it is migrated. The only difference is that
//! strings with characters that would change how the keywords are parsed are always quoted.

use std::fmt;

use anyhow::{Context, bail};
use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};

/// Stands for NaN and infinite numbers, which JSON does not have. The null character cannot
/// be in the string sent by an actor unless it is escaped.
const NON_FINITE: [(&str, &str, &str); 3] = [
    ("NaN", "\"\\u0000nan\"", "\0nan"),
    ("-Infinity", "\"\\u0000-inf\"", "\0-inf"),
    ("Infinity", "\"\\u0000inf\"", "\0inf"),
];

/// A JSON value. In contrast with `serde_json::Value`, it keeps the order of the objects,
/// which sets the order of the values of a keyword.
#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    /// As written by [`Display`](fmt::Display).
    Number(String),
    String(String),
    List(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    /// Removes and returns a member of an object.
    fn take(self, name: &str) -> Option<Json> {
        match self {
            Json::Object(items) => items
                .into_iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct JsonVisitor;

        impl<'de> Visitor<'de> for JsonVisitor {
            type Value = Json;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a JSON value")
            }

            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }

            fn visit_bool<E>(self, value: bool) -> Result<Json, E> {
                Ok(Json::Bool(value))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Json, E> {
                Ok(Json::Number(value.to_string()))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Json, E> {
                Ok(Json::Number(value.to_string()))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Json, E> {
                // Debug keeps the decimal point (5.0) and uses exponents, as Python.
                Ok(Json::Number(format!("{value:?}")))
            }

            fn visit_str<E>(self, value: &str) -> Result<Json, E> {
                let number = NON_FINITE.iter().find(|(_, _, mark)| *mark == value);
                Ok(match number {
                    Some((_, _, mark)) => Json::Number(mark[1..].to_string()),
                    None => Json::String(value.to_string()),
                })
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Json::List(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = map.next_entry()? {
                    items.push(item);
                }
                Ok(Json::Object(items))
            }
        }

        deserializer.deserialize_any(JsonVisitor)
    }
}

/// Converts the body of a message from a CLU actor to keywords in the Tron format.
///
/// Returns also the names of the keywords that were skipped, because they have objects inside
/// other objects or lists, or a name that is not valid in Tron. NaN and infinite numbers,
/// which are not valid JSON but are written by Python, are accepted.
pub fn body_to_keywords(body: &str) -> anyhow::Result<(String, Vec<String>)> {
    let body: Json = serde_json::from_str(&mark_non_finite(body))
        .context("the body of the message is not valid JSON")?;
    let Json::Object(items) = body else {
        bail!("the body of the message is not a JSON object");
    };

    let mut keywords = Vec::new();
    let mut skipped = Vec::new();
    for (name, value) in split_exceptions(items) {
        match format_value(&value, true) {
            Some(value) if is_valid_name(&name) => keywords.push(if value.trim().is_empty() {
                name
            } else {
                format!("{name}={value}")
            }),
            _ => skipped.push(name),
        }
    }
    Ok((keywords.join("; "), skipped))
}

/// Replaces NaN and infinite numbers with strings that identify them.
fn mark_non_finite(body: &str) -> String {
    let mut output = String::with_capacity(body.len());
    let mut in_string = false;
    let mut rest = body;
    while let Some(c) = rest.chars().next() {
        if !in_string
            && let Some((text, mark, _)) = NON_FINITE
                .iter()
                .find(|(text, _, _)| rest.starts_with(text))
        {
            output.push_str(mark);
            rest = &rest[text.len()..];
            continue;
        }
        let mut length = c.len_utf8();
        if in_string && c == '\\' {
            // Copy also the escaped character, which can be a quote.
            length += rest[length..].chars().next().map_or(0, char::len_utf8);
        } else if c == '"' {
            in_string = !in_string;
        }
        output.push_str(&rest[..length]);
        rest = &rest[length..];
    }
    output
}

/// If the keywords `error` or `exception` are objects, moves their contents to
/// `exception_info` and leaves only the message.
fn split_exceptions(mut items: Vec<(String, Json)>) -> Vec<(String, Json)> {
    for name in ["error", "exception"] {
        let Some((_, value)) = items.iter_mut().find(|(key, _)| key == name) else {
            continue;
        };
        if !matches!(value, Json::Object(_)) {
            continue;
        }
        let info = value.clone();
        *value = info
            .clone()
            .take("message")
            .unwrap_or(Json::String(String::new()));
        match items.iter_mut().find(|(key, _)| key == "exception_info") {
            Some((_, current)) => *current = info,
            None => items.push(("exception_info".to_string(), info)),
        }
    }
    items
}

/// Formats a value. Returns `None` for objects inside other objects or lists.
fn format_value(value: &Json, allow_object: bool) -> Option<String> {
    let join = |values: Vec<Option<String>>| -> Option<String> {
        Some(values.into_iter().collect::<Option<Vec<_>>>()?.join(","))
    };
    match value {
        Json::Null => Some("None".to_string()),
        Json::Bool(true) => Some("T".to_string()),
        Json::Bool(false) => Some("F".to_string()),
        Json::Number(number) => Some(number.clone()),
        Json::String(text) => Some(format_string(text)),
        Json::List(items) => join(items.iter().map(|item| format_value(item, false)).collect()),
        Json::Object(items) if allow_object => join(
            items
                .iter()
                .map(|(_, item)| format_value(item, false))
                .collect(),
        ),
        Json::Object(_) => None,
    }
}

/// Quotes a string if needed.
fn format_string(text: &str) -> String {
    let is_plain =
        |c: char| c.is_ascii_graphic() && !matches!(c, ';' | ',' | '=' | '"' | '\'' | '\\');
    // Actors can quote the strings themselves.
    if text.chars().all(is_plain) || is_quoted(text) {
        return text.to_string();
    }
    // Escapes the characters that are not ASCII, as Python does.
    let mut output = String::from('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => output.extend(['\\', c]),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            ' '..='~' => output.push(c),
            _ => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    output.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    output.push('"');
    output
}

/// Whether the text is a single string with quotes, in one line.
fn is_quoted(text: &str) -> bool {
    let Some(quote @ ('"' | '\'')) = text.chars().next() else {
        return false;
    };
    let Some(inner) = text[1..].strip_suffix(quote) else {
        return false;
    };
    let mut escaped = false;
    for c in inner.chars() {
        if !(' '..='~').contains(&c) || (c == quote && !escaped) {
            return false;
        }
        escaped = c == '\\' && !escaped;
    }
    !escaped
}

/// Whether Tron accepts the name of a keyword.
fn is_valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::keywords::Keywords;

    fn convert(body: &str) -> String {
        let (keywords, skipped) = body_to_keywords(body).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        keywords
    }

    /// The expected values were generated with CLU 2.6.2a1.
    #[test]
    fn matches_the_output_of_legacy_actors() {
        assert_eq!(
            convert(
                r#"{"a": 1, "b": 5.0, "c": true, "d": null, "e": "text", "f": "two words",
                    "g": [1, false, "x y"], "h": {"z": 1, "y": "b"}, "i": "", "j": [],
                    "k": "say \"hi\" é"}"#
            ),
            r#"a=1; b=5.0; c=T; d=None; e=text; f="two words"; g=1,F,"x y"; h=1,b; i; j; k="say \"hi\" \u00e9""#
        );
    }

    #[test]
    fn accepts_non_finite_numbers() {
        assert_eq!(
            convert(r#"{"fwhm": NaN, "x": [-Infinity, Infinity], "t": "\"NaN\" NaN"}"#),
            r#"fwhm=nan; x=-inf,inf; t="\"NaN\" NaN""#
        );
    }

    #[test]
    fn quotes_strings_that_change_the_keywords() {
        assert_eq!(
            convert(r#"{"a": "x;y=1", "b": "1,2", "c": "x\ny", "d": "'q z'", "e": "'a';b='c'"}"#),
            r#"a="x;y=1"; b="1,2"; c="x\ny"; d='q z'; e="'a';b='c'""#
        );
    }

    #[test]
    fn splits_exceptions() {
        assert_eq!(
            convert(r#"{"error": {"module": "m", "message": "it failed"}}"#),
            r#"error="it failed"; exception_info=m,"it failed""#
        );
        assert_eq!(convert(r#"{"error": "bad"}"#), "error=bad");
    }

    #[test]
    fn skips_keywords_that_cannot_be_represented() {
        let (keywords, skipped) =
            body_to_keywords(r#"{"a": {"b": {"c": 1}}, "l": [{"x": 1}], "a b": 1, "ok": 2}"#)
                .unwrap();
        assert_eq!(keywords, "ok=2");
        assert_eq!(skipped, ["a", "l", "a b"]);
    }

    #[test]
    fn rejects_other_messages() {
        assert!(body_to_keywords("[1]").is_err());
        assert!(body_to_keywords("{").is_err());
    }

    #[test]
    fn strings_survive_a_round_trip() {
        for text in ["a;b", "it's", "a\\b \"c\"", "x\r\n\ty", "é \u{1F600}", "\\"] {
            let keywords = convert(&json!({ "key": text }).to_string());
            assert!(!keywords.contains(['\r', '\n']));
            assert_eq!(
                Keywords::parse(&keywords).get("key"),
                Some(&json!(text)),
                "{keywords}"
            );
        }
    }
}
