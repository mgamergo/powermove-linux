//! Native clients already own parsed JSON. Preserve the JavaScript wire
//! semantics without serializing it and parsing a second time.
use super::{
    Map, ParseError, Value, parse, parse::MAX_DEPTH, string::utf16_order_matches_bytes,
    write::Output,
};
use serde_json::Value as Json;

/// Converts a parsed JSON value into the editable document model.
pub fn from_serde(value: &Json) -> Result<Value, ParseError> {
    fn convert(value: &Json, depth: usize) -> Option<Value> {
        Some(match value {
            Json::Null => Value::Null,
            Json::Bool(v) => Value::Bool(*v),
            Json::Number(n) => Value::Number(n.as_f64()?),
            Json::String(s) => Value::String(s.into()),
            Json::Array(_) | Json::Object(_) if depth == MAX_DEPTH => return None,
            Json::Array(items) => {
                let mut result = Vec::with_capacity(items.len());
                for item in items {
                    result.push(convert(item, depth + 1)?);
                }
                Value::Array(result)
            }
            Json::Object(map) => {
                let mut members = Vec::with_capacity(map.len());
                for (key, field) in map {
                    members.push((key.into(), convert(field, depth + 1)?));
                }
                Value::Object(Map::from_members(&mut members, 0))
            }
        })
    }
    // Retain the original byte offset on invalid nesting and support numbers
    // outside the f64 range when serde_json enables arbitrary precision.
    convert(value, 0).map_or_else(|| parse(&value.to_string()), Ok)
}

/// Canonical wire text for a tool result, without allocating a second tree.
pub fn canonical_from_serde(value: &Json) -> Result<String, ParseError> {
    fn write(value: &Json, out: &mut String, depth: usize) -> Option<()> {
        match value {
            Json::Null => out.push_str("null"),
            Json::Bool(v) => out.push_str(if *v { "true" } else { "false" }),
            Json::Number(n) => out.number(n.as_f64()?),
            Json::String(s) => out.quoted_str(s),
            Json::Array(_) | Json::Object(_) if depth == MAX_DEPTH => return None,
            Json::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write(item, out, depth + 1)?;
                }
                out.push(']');
            }
            Json::Object(map) => {
                let mut fields: Vec<_> = map.iter().collect();
                if map.keys().all(|k| utf16_order_matches_bytes(k.as_bytes())) {
                    fields.sort_unstable_by_key(|(key, _)| *key);
                } else {
                    fields
                        .sort_unstable_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
                }
                out.push('{');
                for (i, (key, field)) in fields.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.quoted_str(key);
                    out.push(':');
                    write(field, out, depth + 1)?;
                }
                out.push('}');
            }
        }
        Some(())
    }
    let mut out = String::new();
    match write(value, &mut out, 0) {
        Some(()) => Ok(out),
        None => parse(&value.to_string()).map(|v| super::to_canonical_string(&v)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wire_and_tree_match_javascript_numbers_strings_and_key_order() {
        let input = json!({
            "z": [null, true, "𐍈\n\t\\\"\u{1}", f64::MIN_POSITIVE, -0.0, 1e21, 3.5e-8],
            "Ⅷ": {"\u{e000}": 5, "😀": 6, "a": false},
            "a": [i64::MIN, i64::MAX, u64::MAX, 9_007_199_254_740_993u64, 5e-324, f64::MAX],
        });
        let original = parse(&input.to_string()).unwrap();
        assert!(from_serde(&input).unwrap().identical(&original));
        assert_eq!(
            canonical_from_serde(&input).unwrap(),
            super::super::to_canonical_string(&original)
        );
    }

    #[test]
    fn nesting_limit_includes_empty_containers_and_preserves_offsets() {
        let mut input = json!([]);
        for _ in 1..MAX_DEPTH {
            input = Json::Array(vec![input]);
        }
        assert_eq!(canonical_from_serde(&input).unwrap(), input.to_string());
        assert!(from_serde(&input).is_ok());
        let nested = Json::Object([("x".into(), input)].into_iter().collect());
        let err = parse(&nested.to_string()).unwrap_err();
        assert_eq!(from_serde(&nested).unwrap_err(), err);
        assert_eq!(canonical_from_serde(&nested).unwrap_err(), err);
    }
}
