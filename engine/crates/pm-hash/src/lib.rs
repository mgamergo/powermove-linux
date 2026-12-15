//! Byte identities shared by the document, media and migration crates.
use sha2::{Digest, Sha256};
use std::{fs::File, io};

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 15) as usize] as char);
    }
    out
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&sha256(bytes))
}

/// The v2 import hint for a file or an embedded byte range. It cannot prove
/// identity. Callers retain responsibility for verifying the open file.
pub fn sampled_fingerprint(file: &File, base: u64, size: u64) -> io::Result<String> {
    base.checked_add(size)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "media range overflow"))?;
    let sample = size.min(64 * 1024);
    let last = size - sample;
    let mut hash = Sha256::new();
    hash.update(format!("powermove-media-v2\n{size}\n"));
    let mut buf = vec![0; sample as usize];
    // At exactly 64 KiB + 1 the middle coincides with the start.
    for offsets in [0, last / 2, last].chunk_by(|a, b| a == b) {
        let offset = base + offsets[0];
        #[cfg(unix)]
        std::os::unix::fs::FileExt::read_exact_at(file, &mut buf, offset)?;
        #[cfg(not(unix))]
        {
            use io::{Read, Seek, SeekFrom};
            let mut input = file;
            input.seek(SeekFrom::Start(offset))?;
            input.read_exact(&mut buf)?;
        }
        hash.update(&buf);
    }
    Ok(format!("v2:{size}:{}", hex(&hash.finalize())))
}
