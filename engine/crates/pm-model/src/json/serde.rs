//! Native clients already own parsed JSON. Preserve the JavaScript wire
//! semantics without serializing it and parsing a second time.
use super::{
    Map, ParseError, Value, parse,
    parse::MAX_DEPTH,
    string::utf16_order_matches_bytes,
    write::{JsonTree, Output, View},
};
use serde_json::Value as Json;

/// The same value, key order and errors as parsing the canonical text. This
/// strict conversion rejects unpaired surrogates instead of replacing them.
pub fn to_serde<T: JsonTree>(tree: &T) -> serde_json::Result<Json> {
    fn convert<T: JsonTree>(tree: &T, depth: usize) -> Option<Json> {
        Some(match tree.view() {
            View::Null => Json::Null,
            View::Bool(v) => Json::Bool(v),
            View::Number(n) if !n.is_finite() => Json::Null,
            View::Number(n) if n.fract() == 0. && n.abs() <= 9_007_199_254_740_991. => {
                Json::from(n as i64)
            }
            // serde_json's decimal rounding and choice of integer or float
            // depend on the number's spelling and enabled Cargo features.
            View::Number(n) => serde_json::from_str(ryu_js::Buffer::new().format_finite(n)).ok()?,
            View::String(text) => Json::String(text.as_str()?.to_owned()),
            View::Array(_) | View::Object(_) if depth >= 127 => return None,
            View::Array(items) => {
                let mut result = Vec::with_capacity(items.len());
                for item in items {
                    result.push(convert(item, depth + 1)?);
                }
                Json::Array(result)
            }
            View::Object(map) => {
                let mut result = serde_json::Map::with_capacity(map.len());
                for (key, field) in map {
                    let key = key.as_str()?;
                    // Let the canonical writer handle UTF-16 reordering and
                    // the parser handle its private raw-value sentinels.
                    if !utf16_order_matches_bytes(key.as_bytes())
                        || key.starts_with("$serde_json::private::")
                    {
                        return None;
                    }
                    result.insert(key.to_owned(), convert(field, depth + 1)?);
                }
                Json::Object(result)
            }
        })
    }
    convert(tree, 0).map_or_else(
        || serde_json::from_str(&super::to_canonical_string(tree)),
        Ok,
    )
}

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
    fn strict_output_matches_canonical_wire_including_errors_and_number_kinds() {
        let check = |value: &Value| {
            let expected = serde_json::from_str::<Json>(&super::super::to_canonical_string(value));
            let outcome = |r: serde_json::Result<Json>| {
                r.map(|v| v.to_string()).map_err(|error| error.to_string())
            };
            assert_eq!(outcome(to_serde(value)), outcome(expected));
        };
        for raw in [
            r#"{"z":[true,null,false,"café\n",0,-0,1,-10,0.0032,1e-9,1e21,1e400],"a":1}"#,
            r#"{"\uffff":0,"\ud800\udc00":1}"#,
            r#"{"s":"\ud800"}"#,
            r#"{"\udc01":"s"}"#,
            r#"{"$serde_json::private::RawValue":"null"}"#,
        ] {
            check(&parse(raw).unwrap());
        }
        for n in [
            f64::NAN,
            f64::MIN_POSITIVE,
            f64::MAX,
            i64::MAX as f64,
            u64::MAX as f64,
        ] {
            check(&Value::Number(n));
        }
        let mut nested = Value::Null;
        for _ in 0..128 {
            nested = Value::Array(vec![nested]);
        }
        check(&nested);
    }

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
