//! Sampled file fingerprint for media identity.

use crate::error::Result;
use std::fs::File;
use std::path::Path;

/// The renderer's import fingerprint (`legacy/core/media.ts`,
/// `main/media-path-cache.ts`): SHA-256 over a header and three 64 KiB
/// samples (start, middle, end). It can collide (appendix A item 22), so it
/// is only a hint for finding a file's full hash.
pub fn sampled_fingerprint(path: &Path) -> Result<String> {
    let f = File::open(path)?;
    Ok(pm_hash::sampled_fingerprint(&f, 0, f.metadata()?.len())?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::path::PathBuf;

    fn tmp(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let p = dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn fingerprint_matches_the_typescript_algorithm() {
        let dir = tempfile::Builder::new()
            .prefix("pm-media-hash-")
            .tempdir()
            .unwrap();
        // Small file: one sample of the whole file, offsets deduplicated.
        let p = tmp(&dir, "small.bin", b"hello");
        let mut h = Sha256::new();
        h.update(b"powermove-media-v2\n5\nhello");
        let want: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(sampled_fingerprint(&p).unwrap(), format!("v2:5:{want}"));
        // Large file: start, middle, end samples.
        let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let p = tmp(&dir, "large.bin", &data);
        let mut h = Sha256::new();
        h.update(b"powermove-media-v2\n300000\n");
        let mid = (300_000 - 65_536) / 2;
        h.update(&data[..65_536]);
        h.update(&data[mid..mid + 65_536]);
        h.update(&data[300_000 - 65_536..]);
        let want: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            sampled_fingerprint(&p).unwrap(),
            format!("v2:300000:{want}")
        );
    }
    #[test]
    fn embedded_sample_deduplicates_offsets_and_stays_in_range() {
        let bytes: Vec<u8> = (0..65_540u32).map(|i| (i % 251) as u8).collect();
        let mut file = tempfile::tempfile().unwrap();
        std::io::Write::write_all(&mut file, &bytes).unwrap();
        let mut expected = Sha256::new();
        expected.update(b"powermove-media-v2\n65537\n");
        expected.update(&bytes[2..65_538]);
        expected.update(&bytes[3..65_539]);
        assert_eq!(
            pm_hash::sampled_fingerprint(&file, 2, 65_537).unwrap(),
            format!("v2:65537:{:x}", expected.finalize())
        );
        assert!(pm_hash::sampled_fingerprint(&file, 4, 65_537).is_err());
        assert!(pm_hash::sampled_fingerprint(&file, u64::MAX, 2).is_err());
    }
}
