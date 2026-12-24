//! Keywords in the Tron format, as `key1=value; key2=1,T,"a string"; key3`.
//!
//! The grammar is the one in `tron/Parsing/keys.py`.

use serde::ser::{Serialize, SerializeMap, Serializer};
use serde_json::{Number, Value};

/// Keyword to which the text that cannot be parsed is assigned, as Tron does.
pub const UNPARSED: &str = "UNPARSEDTEXT";

/// Keywords of a reply, in order. It is serialised as a JSON object.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Keywords(Vec<(String, Value)>);

impl Keywords {
    /// Parses the keywords of a reply. It never fails: if part of the text is not valid, it
    /// is assigned to the keyword [`UNPARSED`].
    ///
    /// A keyword with a single value is converted to a scalar, with several values to a
    /// list, and without values to null. Quoted values are always strings.
    pub fn parse(text: &str) -> Self {
        let mut keywords = Self::default();
        let mut rest = text.trim_start();
        while !rest.is_empty() {
            let Some((name, value, tail)) = parse_keyword(rest) else {
                keywords.insert(
                    UNPARSED,
                    Value::String(rest.trim_end().to_string()),
                );
                break;
            };
            keywords.insert(name, value);
            rest = tail.trim_start();
        }
        keywords
    }

    /// Sets the value of a keyword. If it already exists, it keeps its position.
    pub fn insert(&mut self, name: &str, value: Value) {
        match self.0.iter_mut().find(|(key, _)| key == name) {
            Some((_, current)) => *current = value,
            None => self.0.push((name.to_string(), value)),
        }
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    /// Removes the keywords for whose name the function returns false.
    pub fn retain(&mut self, mut condition: impl FnMut(&str) -> bool) {
        self.0.retain(|(name, _)| condition(name));
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Serialize for Keywords {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (name, value) in &self.0 {
            map.serialize_entry(name, value)?;
        }
        map.end()
    }
}

/// Parses one keyword. Returns its name, its value, and the text after it.
fn parse_keyword(text: &str) -> Option<(&str, Value, &str)> {
    if !text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
        return None;
    }
    let end = text
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(text.len());
    let (name, rest) = text.split_at(end);
    let rest = rest.trim_start();

    if rest.is_empty() {
        return Some((name, Value::Null, rest));
    }
    if let Some(rest) = rest.strip_prefix(';') {
        return Some((name, Value::Null, rest));
    }
    let mut rest = rest.strip_prefix('=')?;

    let mut values = Vec::new();
    loop {
        let (value, tail) = parse_value(rest.trim_start());
        values.push(value);
        rest = tail.trim_start();
        match rest.strip_prefix(',') {
            Some(tail) => rest = tail,
            None => break,
        }
    }
    let rest = rest.strip_prefix(';').unwrap_or(rest);

    let value = if values.len() == 1 {
        values.remove(0)
    } else {
        Value::Array(values)
    };
    Some((name, value, rest))
}

/// Parses one value. Returns it and the text after it.
fn parse_value(text: &str) -> (Value, &str) {
    if let Some(quote @ ('"' | '\'')) = text.chars().next() {
        let (value, rest) = parse_string(&text[1..], quote);
        return (Value::String(value), rest);
    }
    let end = text
        .find(|c: char| matches!(c, ';' | ',') || c.is_ascii_whitespace())
        .unwrap_or(text.len());
    let (word, rest) = text.split_at(end);
    (convert(word), rest)
}

/// Parses a string after its opening quote. A string that is not closed extends to the end.
///
/// The escape sequences are those of JSON, which CLU uses to write strings. Any other
/// backslash is kept.
fn parse_string(text: &str, quote: char) -> (String, &str) {
    let mut value = String::new();
    let mut chars = text.char_indices();
    while let Some((index, c)) = chars.next() {
        if c == quote {
            return (value, &text[index + 1..]);
        }
        if c != '\\' {
            value.push(c);
            continue;
        }
        match chars.next() {
            Some((_, c @ ('\\' | '"' | '\'' | '/'))) => value.push(c),
            Some((_, 'n')) => value.push('\n'),
            Some((_, 'r')) => value.push('\r'),
            Some((_, 't')) => value.push('\t'),
            Some((start, 'u')) => match parse_unicode(&text[start + 1..]) {
                Some((c, length)) => {
                    value.push(c);
                    // The escape sequence is ASCII, so bytes and characters are the same.
                    chars.nth(length - 1);
                }
                None => value.push_str("\\u"),
            },
            Some((_, c)) => value.extend(['\\', c]),
            None => value.push('\\'),
        }
    }
    (value, "")
}

/// Decodes the digits of a `\uXXXX` sequence, which may be the first one of a surrogate
/// pair. Returns the character and the number of bytes read.
fn parse_unicode(text: &str) -> Option<(char, usize)> {
    let digits = |start: usize| -> Option<u32> {
        let digits = text.get(start..start + 4)?;
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(digits, 16).ok()
    };
    let high = digits(0)?;
    if let Some(c) = char::from_u32(high) {
        return Some((c, 4));
    }
    if text.get(4..6)? != "\\u" {
        return None;
    }
    let low = digits(6)?;
    if !(0xD800..0xDC00).contains(&high) || !(0xDC00..0xE000).contains(&low) {
        return None;
    }
    let code = 0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00);
    char::from_u32(code).map(|c| (c, 10))
}

/// Infers the type of a value without quotes.
///
/// JSON does not have NaN or infinite numbers, so they are converted to null.
fn convert(word: &str) -> Value {
    if word.is_empty() || word.eq_ignore_ascii_case("none") {
        return Value::Null;
    }
    if word.eq_ignore_ascii_case("t") {
        return Value::Bool(true);
    }
    if word.eq_ignore_ascii_case("f") {
        return Value::Bool(false);
    }
    if let Ok(integer) = word.parse::<i64>() {
        return Value::from(integer);
    }
    if let Ok(integer) = word.parse::<u64>() {
        return Value::from(integer);
    }
    if let Ok(float) = word.parse::<f64>() {
        return Number::from_f64(float).map_or(Value::Null, Value::Number);
    }
    Value::String(word.to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse(text: &str) -> String {
        serde_json::to_string(&Keywords::parse(text)).unwrap()
    }

    fn value(text: &str) -> Value {
        Keywords::parse(&format!("key={text}"))
            .get("key")
            .unwrap()
            .clone()
    }

    #[test]
    fn infers_the_types_of_the_values() {
        assert_eq!(value("42"), json!(42));
        assert_eq!(value("-1.5e3"), json!(-1500.0));
        assert_eq!(value("18446744073709551615"), json!(u64::MAX));
        assert_eq!(value("T"), json!(true));
        assert_eq!(value("f"), json!(false));
        assert_eq!(value("None"), json!(null));
        assert_eq!(value("0x85"), json!("0x85"));
        assert_eq!(value("ArcLamp"), json!("ArcLamp"));
    }

    #[test]
    fn quoted_values_are_strings() {
        assert_eq!(value(r#""42""#), json!("42"));
        assert_eq!(value("'T'"), json!("T"));
        assert_eq!(value(r#""""#), json!(""));
    }

    #[test]
    fn non_finite_numbers_are_null() {
        // Sent by the TCC when it does not have a target.
        assert_eq!(
            parse("TCCPos=nan,NaN,-inf; AxePos=120.999370,45.0"),
            r#"{"TCCPos":[null,null,null],"AxePos":[120.99937,45.0]}"#
        );
    }

    #[test]
    fn separators_are_ignored_inside_strings() {
        assert_eq!(
            parse(r#"text='y0,y1=850,1400 q"; x'; other = "a;b" , 2;last"#),
            r#"{"text":"y0,y1=850,1400 q\"; x","other":["a;b",2],"last":null}"#
        );
    }

    #[test]
    fn decodes_escape_sequences() {
        assert_eq!(
            value(r#""comment=\"FPI A\"; a\\b\n""#),
            json!("comment=\"FPI A\"; a\\b\n")
        );
        assert_eq!(
            value(r#""\u00e9 \ud83d\ude00 é""#),
            json!("é \u{1F600} é")
        );
        // Not valid sequences.
        assert_eq!(
            value(r#""\d \u12 \ud83d x""#),
            json!(r"\d \u12 \ud83d x")
        );
        assert_eq!(value(r#""\"#), json!("\\"));
    }

    #[test]
    fn empty_values_are_null() {
        assert_eq!(value("1,,3"), json!([1, null, 3]));
        assert_eq!(value("1,"), json!([1, null]));
        assert_eq!(parse("a=; b"), r#"{"a":null,"b":null}"#);
        assert_eq!(parse("  "), "{}");
    }

    #[test]
    fn repeated_keywords_keep_the_last_value() {
        assert_eq!(parse("a=1; b=2; a=3"), r#"{"a":3,"b":2}"#);
    }

    #[test]
    fn keeps_the_text_that_cannot_be_parsed() {
        assert_eq!(
            parse("a=1; 3x=2; b=1"),
            r#"{"a":1,"UNPARSEDTEXT":"3x=2; b=1"}"#
        );
        assert_eq!(
            value(r#""not closed; b=1"#),
            json!("not closed; b=1")
        );
    }
}
