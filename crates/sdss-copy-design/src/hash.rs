//! The `assignment_hash` of a design, as computed by mugatu.

use md5::{Digest, Md5};

/// The `assignment_hash` of a design with these (holeid, carton_to_target pk)
/// assignments, formatted as a UUID (`targetdb.design.assignment_hash` is a `uuid`).
///
/// This is mugatu's `assignment_hash`
/// (<https://github.com/sdss/mugatu/blob/655e5e5eedf04e85cad1ed92710637e8f468c61a/python/mugatu/designs_to_targetdb.py#L242>):
/// the MD5 hash of the JSON object `{"carton_to_target": [...], "hole_id": [...]}` with the
/// assignments sorted by holeid, serialised as Python's `json.dumps` does by default.
/// Only the assigned fibres are included.
pub fn assignment_hash<'a>(assignments: impl IntoIterator<Item = (&'a str, i64)>) -> String {
    let mut assignments: Vec<(&str, i64)> = assignments.into_iter().collect();
    // Hole ids are unique in a design; the pk only makes the order deterministic.
    assignments.sort_unstable();
    let pks: Vec<String> = assignments.iter().map(|(_, pk)| pk.to_string()).collect();
    let holeids: Vec<String> = assignments
        .iter()
        .map(|(holeid, _)| json_string(holeid))
        .collect();
    let json = format!(
        "{{\"carton_to_target\": [{}], \"hole_id\": [{}]}}",
        pks.join(", "),
        holeids.join(", ")
    );
    let hex: String = Md5::digest(json.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// A JSON string, escaped as Python's `json.dumps` does by default (`ensure_ascii=True`).
fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            _ => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // The expected hashes were computed with mugatu's code (Python's `json` and `hashlib`).

    #[test]
    fn hash() {
        assert_eq!(
            assignment_hash([]),
            "abf5f9cb-983e-2d68-b457-a677aa496f33"
        );
        // Sorted by holeid, as strings.
        assert_eq!(
            assignment_hash([("R+13C1", 1234567), ("R-1C2", 42), ("R+1C10", 9)]),
            "1edac879-c749-9834-5a52-0efa3cfd563b"
        );
        assert_eq!(
            assignment_hash([("R-1C2", 42), ("R+1C10", 9), ("R+13C1", 1234567)]),
            "1edac879-c749-9834-5a52-0efa3cfd563b"
        );
        assert_eq!(
            assignment_hash([("a\"\\\n\u{01}é😀", 5)]),
            "b410683f-57b9-ec30-abfe-6abe24740561"
        );
    }

    #[test]
    fn json_strings() {
        assert_eq!(json_string("R+13C1"), "\"R+13C1\"");
        assert_eq!(
            json_string("a\"\\\n\u{01}é😀\u{7f}"),
            r#""a\"\\\n\u0001\u00e9\ud83d\ude00\u007f""#
        );
    }
}
