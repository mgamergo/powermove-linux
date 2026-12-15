//! Deterministic dither (sections 9 and 17).
//!
//! Blue-noise RPDF of ±0.5 LSB, seeded by frame and pixel, added after the matrix in
//! the output domain. Offsets are `(rank + 0.5) / 4096 − 0.5` from a 64×64
//! void-and-cluster rank tile (Ulichney 1993), so |offset| < 0.5 and values already on
//! the output grid round back to themselves. Each frame and channel shifts the tile by
//! a PCG hash of `frame × 4 + channel`. Alpha is never dithered.
//!
//! The build computes the tile with portable `libm::exp`. CPU conversion and
//! GPU uploads read the same pinned ranks without a first-use allocation.

#[cfg(test)]
mod generate;

/// Tile side.
pub const SIZE: usize = 64;
const N: usize = SIZE * SIZE;
static TILE: [u16; N] = include!(concat!(env!("OUT_DIR"), "/dither_tile.rs"));
static OFFSETS: [f64; N] = {
    let mut offsets = [0.; N];
    let mut i = 0;
    while i < N {
        offsets[i] = (TILE[i] as f64 + 0.5) / N as f64 - 0.5;
        i += 1;
    }
    offsets
};

/// Ranks 0..4095, each exactly once, row-major.
pub fn tile() -> &'static [u16] {
    &TILE
}

/// PCG output permutation (O'Neill): deterministic on every device.
pub fn hash_u32(x: u32) -> u32 {
    let state = x.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let word = ((state >> ((state >> 28) + 4)) ^ state).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

fn shift(frame: u32, channel: u32) -> (usize, usize) {
    let h = hash_u32(frame.wrapping_mul(4).wrapping_add(channel));
    ((h & 63) as usize, ((h >> 6) & 63) as usize)
}

#[inline]
fn offset(x: usize, y: usize, (ox, oy): (usize, usize)) -> f64 {
    OFFSETS[(y.wrapping_add(oy) & 63) * SIZE + (x.wrapping_add(ox) & 63)]
}

/// The dither offset in (−0.5, 0.5) LSB for pixel (`x`, `y`) of `channel` (0 = Y′,
/// 1 = Cb, 2 = Cr, or R, G, B) in frame `frame`. Chroma planes pass chroma-site
/// coordinates.
pub fn dither_offset(frame: u32, x: u32, y: u32, channel: u32) -> f64 {
    offset(x as usize, y as usize, shift(frame, channel))
}

/// Shifts for the three colour channels, computed once per frame.
pub struct FrameDither([(usize, usize); 3]);

impl FrameDither {
    pub fn new(frame: u32) -> Self {
        Self(std::array::from_fn(|ch| shift(frame, ch as u32)))
    }

    /// Pass chroma-site coordinates for subsampled chroma. Channels are 0..3.
    #[inline]
    pub fn at(&self, x: usize, y: usize, channel: usize) -> f64 {
        offset(x, y, self.0[channel])
    }
}

/// Quantizes `value` (in output code units, unrounded) with the dither of
/// pixel (`x`, `y`) in `channel` of `frame`: the offset is added before
/// rounding half to even, so values already on the output grid stay on it.
pub fn apply(value: f64, frame: u32, x: u32, y: u32, channel: u32) -> f64 {
    (value + dither_offset(frame, x, y, channel)).round_ties_even()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn cached_shifts_match_the_reference_for_every_tile_position() {
        for frame in [0, 1, u32::MAX] {
            let cached = FrameDither::new(frame);
            for ch in 0..3 {
                for y in 0..SIZE {
                    for x in 0..SIZE {
                        assert_eq!(
                            cached.at(x, y, ch),
                            dither_offset(frame, x as u32, y as u32, ch as u32),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn tile_is_a_permutation() {
        let mut seen = vec![false; N];
        for &r in tile() {
            assert!(!seen[r as usize]);
            seen[r as usize] = true;
        }
    }

    /// Blue noise: low-frequency power is far below white noise's share (8/4095).
    #[test]
    fn tile_is_high_pass() {
        let t = tile();
        let mean = (N as f64 - 1.0) / 2.0;
        let (mut low, mut total) = (0.0, 0.0);
        for v in 0..SIZE {
            for u in 0..SIZE {
                if u == 0 && v == 0 {
                    continue;
                }
                let (mut re, mut im) = (0.0, 0.0);
                for y in 0..SIZE {
                    for x in 0..SIZE {
                        let a = 2.0 * std::f64::consts::PI * ((u * x + v * y) as f64) / SIZE as f64;
                        let s = t[y * SIZE + x] as f64 - mean;
                        re += s * a.cos();
                        im -= s * a.sin();
                    }
                }
                let p = re * re + im * im;
                total += p;
                if u.min(SIZE - u) <= 1 && v.min(SIZE - v) <= 1 {
                    low += p;
                }
            }
        }
        assert!(
            low / total < 0.1 * 8.0 / 4095.0,
            "low-frequency fraction {}",
            low / total
        );
    }

    /// Pins the tile: any change to the generator changes every dithered export.
    #[test]
    fn tile_is_pinned() {
        let bytes: Vec<u8> = tile().iter().flat_map(|r| r.to_le_bytes()).collect();
        let digest = Sha256::digest(&bytes);
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, PINNED_TILE_SHA256);
    }

    pub(crate) const PINNED_TILE_SHA256: &str =
        "007e1ea0161e008f838588ebdb239ebfca6b4f4338f30e5c6c1c54e27c943443";

    /// The tile depends on `exp` to the last bit: macOS's `exp` (which S2's prototype
    /// used) and libm's give different tiles. libm keeps it identical on every platform;
    /// both are valid blue noise.
    #[test]
    fn tile_is_generated_with_the_portable_exp() {
        assert_eq!(tile(), generate::generate(libm::exp));
        let platform = generate::generate(f64::exp);
        let differing = platform.iter().zip(tile()).filter(|(a, b)| a != b).count();
        if differing > 0 {
            let mut seen = vec![false; N];
            platform.iter().for_each(|&r| seen[r as usize] = true);
            assert!(
                seen.iter().all(|&s| s),
                "the platform tile is a permutation too"
            );
        }
        eprintln!("{differing} of {N} ranks differ between the platform exp and libm");
    }

    #[test]
    fn offsets_are_rpdf_within_half_an_lsb_and_deterministic() {
        let mut sum = 0.0;
        let mut max: f64 = 0.0;
        for y in 0..64 {
            for x in 0..64 {
                let o = dither_offset(5, x, y, 1);
                assert_eq!(o, dither_offset(5, x, y, 1));
                sum += o;
                max = max.max(o.abs());
            }
        }
        assert!(max < 0.5 && max > 0.499, "max |offset| {max}");
        assert!(sum.abs() < 1e-9, "mean offset {}", sum / 4096.0);
        // Frames and channels shift the tile.
        let differs = (0..64)
            .filter(|&x| dither_offset(0, x, 0, 0) != dither_offset(1, x, 0, 0))
            .count();
        assert!(differs > 32);
        let differs = (0..64)
            .filter(|&x| dither_offset(0, x, 0, 0) != dither_offset(0, x, 0, 1))
            .count();
        assert!(differs > 32);
    }

    #[test]
    fn pcg_hash_matches_reference_values() {
        // pcg_hash from Jarzynski and Olano, "Hash Functions for GPU Rendering" (2020).
        assert_eq!(hash_u32(0), 129_708_002);
        assert_eq!(hash_u32(1), 2_831_084_092);
    }

    #[test]
    fn values_on_the_grid_stay_on_the_grid() {
        for frame in 0..4 {
            for x in 0..64 {
                for code in [0.0, 1.0, 128.0, 1019.0] {
                    assert_eq!(apply(code, frame, x, 7, 0), code);
                }
            }
        }
        // Between codes, the dither picks one of the two neighbors.
        for x in 0..64 {
            let v = apply(10.3, 0, x, 3, 2);
            assert!(v == 10.0 || v == 11.0);
        }
    }
}
