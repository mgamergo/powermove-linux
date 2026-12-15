//! Ulichney void-and-cluster ranking, shared by the build and portability test.

/// Tile side.
pub const SIZE: usize = 64;
const N: usize = SIZE * SIZE;
const SIGMA: f64 = 1.5;

fn kernel(exp: fn(f64) -> f64) -> Vec<f64> {
    let mut k = vec![0.0; N];
    for dy in 0..SIZE {
        for dx in 0..SIZE {
            let wx = dx.min(SIZE - dx) as f64;
            let wy = dy.min(SIZE - dy) as f64;
            k[dy * SIZE + dx] = exp(-(wx * wx + wy * wy) / (2.0 * SIGMA * SIGMA));
        }
    }
    k
}

struct Field<'k> {
    k: &'k [f64],
    energy: Vec<f64>,
}

impl<'k> Field<'k> {
    fn build(k: &'k [f64], bits: &[bool]) -> Self {
        let mut f = Field {
            k,
            energy: vec![0.0; N],
        };
        for (i, &b) in bits.iter().enumerate() {
            if b {
                f.splat(i, 1.0);
            }
        }
        f
    }

    fn splat(&mut self, i: usize, sign: f64) {
        let (x0, y0) = (i % SIZE, i / SIZE);
        for y in 0..SIZE {
            let dy = (y + SIZE - y0) % SIZE;
            for x in 0..SIZE {
                let dx = (x + SIZE - x0) % SIZE;
                self.energy[y * SIZE + x] += sign * self.k[dy * SIZE + dx];
            }
        }
    }

    /// The set pixel with the highest energy (first on ties).
    fn tightest(&self, bits: &[bool]) -> usize {
        let mut best = usize::MAX;
        let mut e = f64::NEG_INFINITY;
        for (i, (&set, &energy)) in bits.iter().zip(&self.energy).enumerate() {
            if set && energy > e {
                e = energy;
                best = i;
            }
        }
        best
    }

    /// The unset pixel with the lowest energy (first on ties).
    fn largest_void(&self, bits: &[bool]) -> usize {
        let mut best = usize::MAX;
        let mut e = f64::INFINITY;
        for (i, (&set, &energy)) in bits.iter().zip(&self.energy).enumerate() {
            if !set && energy < e {
                e = energy;
                best = i;
            }
        }
        best
    }
}

pub fn generate(exp: fn(f64) -> f64) -> Vec<u16> {
    let k = kernel(exp);
    // Initial pattern: 10% of pixels from a fixed xorshift sequence.
    let mut bits = vec![false; N];
    let mut s: u64 = 0x2545_F491_4F6C_DD1D;
    let ones = N / 10;
    let mut placed = 0;
    while placed < ones {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        let i = (s % N as u64) as usize;
        if !bits[i] {
            bits[i] = true;
            placed += 1;
        }
    }
    // Relax: move the tightest cluster into the largest void until stable.
    let mut f = Field::build(&k, &bits);
    loop {
        let c = f.tightest(&bits);
        bits[c] = false;
        f.splat(c, -1.0);
        let v = f.largest_void(&bits);
        bits[v] = true;
        f.splat(v, 1.0);
        if v == c {
            break;
        }
    }
    let prototype = bits.clone();
    let mut rank = vec![0u16; N];
    // Phase 1: remove from the tightest clusters, ranks ones − 1 down to 0.
    let mut b = prototype.clone();
    let mut f1 = Field::build(&k, &b);
    for r in (0..ones).rev() {
        let c = f1.tightest(&b);
        b[c] = false;
        f1.splat(c, -1.0);
        rank[c] = r as u16;
    }
    // Phase 2: fill the largest voids up to half.
    let mut b = prototype;
    let mut f2 = Field::build(&k, &b);
    let mut r = ones;
    while r < N / 2 {
        let v = f2.largest_void(&b);
        b[v] = true;
        f2.splat(v, 1.0);
        rank[v] = r as u16;
        r += 1;
    }
    // Phase 3: the remaining zeros are the minority; fill their tightest clusters.
    let mut inv: Vec<bool> = b.iter().map(|x| !x).collect();
    let mut f3 = Field::build(&k, &inv);
    while r < N {
        let c = f3.tightest(&inv);
        inv[c] = false;
        f3.splat(c, -1.0);
        rank[c] = r as u16;
        r += 1;
    }
    rank
}
