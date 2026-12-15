//! The canonical document hash: SHA-256 of the canonical serialization
//! ([`crate::json::write`]), as 64 lowercase hex digits. The production
//! consistency check (section 6, item 7) compares this with the renderer's
//! `canonicalHash(canonicalProject(PM.proj))` from
//! `apps/desktop/src/shared/canonical-json.ts`.

pub use pm_hash::{hex as to_hex, sha256, sha256_hex};
use sha2::{Digest, Sha256};

use crate::json::write::{JsonTree, Sink, write_canonical, write_canonical_parallel};

struct HashSink(Sha256);

impl Sink for HashSink {
    fn push_str(&mut self, s: &str) {
        self.0.update(s.as_bytes());
    }
}

/// SHA-256 of the canonical serialization, without building the whole string.
pub fn canonical_digest<T: JsonTree>(value: &T) -> [u8; 32] {
    let mut sink = HashSink(Sha256::new());
    write_canonical(value, &mut sink);
    sink.0.finalize().into()
}

/// SHA-256 of the same canonical bytes using the parallel document writer.
pub fn canonical_digest_parallel<T: JsonTree + Sync>(value: &T) -> [u8; 32] {
    let mut sink = HashSink(Sha256::new());
    write_canonical_parallel(value, &mut sink);
    sink.0.finalize().into()
}

/// [`canonical_digest`] as lowercase hex.
pub fn canonical_hash<T: JsonTree>(value: &T) -> String {
    to_hex(&canonical_digest(value))
}

/// 32 bytes as 64 lowercase hex digits.
pub fn hex(digest: &[u8; 32]) -> String {
    to_hex(digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::{Value, parse};

    #[test]
    fn hashes_the_canonical_bytes() {
        // sha256("{}") and sha256("") are well-known.
        assert_eq!(
            canonical_hash(&Value::Object(Default::default())),
            "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let a = parse(r#"{"b":[1,2],"a":"x"}"#).unwrap();
        let b = parse(r#"{"a":"x","b":[1.0,2e0]}"#).unwrap();
        assert_eq!(canonical_hash(&a), canonical_hash(&b));
        assert_eq!(canonical_hash(&a), sha256_hex(br#"{"a":"x","b":[1,2]}"#));
    }

    #[test]
    fn the_parallel_digest_is_the_canonical_digest() {
        // Nested keyframe arrays, unsorted keys and a flat array of numbers.
        let layer = |i: usize, keys: usize| {
            let frames: Vec<String> = (0..keys)
                .map(|k| format!(r#"{{"v":[{k},{i}.5,"é\u0000"],"t":{k}}}"#))
                .collect();
            format!(
                r#"{{"z":{i},"id":"L{i}","keys":[{}],"a":{{"b":[{}]}}}}"#,
                frames.join(","),
                (0..i % 7)
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            )
        };
        let layers: Vec<String> = (0..64)
            .map(|i| layer(i, [1, 120, 400, 4000, 30000][i % 5]))
            .collect();
        let text = format!(
            r#"{{"name":"p","comps":{{"c":{{"layers":[{}]}}}},"big":[{}],"aa":null}}"#,
            layers.join(","),
            (0..70000)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        let value = parse(&text).unwrap();
        assert_eq!(canonical_digest_parallel(&value), canonical_digest(&value));
        for small in ["null", "[]", "{}", r#"{"a":[1,{"b":2}]}"#] {
            let value = parse(small).unwrap();
            assert_eq!(canonical_digest_parallel(&value), canonical_digest(&value));
        }
    }
}
