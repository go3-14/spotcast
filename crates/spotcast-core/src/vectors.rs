//! Vectors stored as 8-bit integers, with one scale per vector. See "Photos" in
//! `docs/ENGINE.md`.

const LEVELS: f32 = 127.0;

/// A vector of unit length, rounded to small integers. `restored = values * scale`.
#[derive(Debug, Clone, PartialEq)]
pub struct Quantized {
    pub scale: f32,
    pub values: Vec<i8>,
}

impl Quantized {
    /// Quantizes a vector. None for empty, non-finite or all-zero input.
    pub fn from_unit(vector: &[f32]) -> Option<Self> {
        if vector.is_empty() || vector.iter().any(|v| !v.is_finite()) {
            return None;
        }
        let largest = vector.iter().fold(0.0_f32, |m, v| m.max(v.abs()));
        if largest == 0.0 {
            return None;
        }
        let scale = largest / LEVELS;
        let values = vector
            .iter()
            .map(|v| (v / scale).round().clamp(-LEVELS, LEVELS) as i8)
            .collect();
        Some(Self { scale, values })
    }

    /// The integers as bytes, for storage.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.values.iter().map(|&v| v as u8).collect()
    }

    pub fn from_bytes(scale: f32, bytes: &[u8]) -> Self {
        Self {
            scale,
            values: bytes.iter().map(|&b| b as i8).collect(),
        }
    }

    /// The approximate original vector.
    pub fn restore(&self) -> Vec<f32> {
        self.values
            .iter()
            .map(|&v| f32::from(v) * self.scale)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small generator, so the test needs no random number crate.
    struct Xorshift(u64);

    impl Xorshift {
        fn next_unit(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            // Map the top 24 bits to [-1, 1).
            ((self.0 >> 40) as f32 / (1 << 23) as f32) - 1.0
        }
    }

    fn random_unit(rng: &mut Xorshift, len: usize) -> Vec<f32> {
        let v: Vec<f32> = (0..len).map(|_| rng.next_unit()).collect();
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        v.into_iter().map(|x| x / norm).collect()
    }

    fn cosine(a: &[f32], b: &[f32]) -> f32 {
        let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
        let na = a.iter().map(|x| x * x).sum::<f32>().sqrt();
        let nb = b.iter().map(|x| x * x).sum::<f32>().sqrt();
        dot / (na * nb)
    }

    #[test]
    fn restored_vectors_keep_their_direction() {
        let mut rng = Xorshift(0x9E37_79B9_7F4A_7C15);
        for _ in 0..100 {
            let original = random_unit(&mut rng, 768);
            let q = Quantized::from_unit(&original).unwrap();
            let back = Quantized::from_bytes(q.scale, &q.to_bytes()).restore();
            assert!(cosine(&original, &back) > 0.999);
        }
    }

    #[test]
    fn empty_non_finite_and_zero_input_is_refused() {
        assert!(Quantized::from_unit(&[]).is_none());
        assert!(Quantized::from_unit(&[0.0, 0.0]).is_none());
        assert!(Quantized::from_unit(&[1.0, f32::NAN]).is_none());
        assert!(Quantized::from_unit(&[f32::INFINITY]).is_none());
    }

    #[test]
    fn largest_value_maps_to_the_limit() {
        let q = Quantized::from_unit(&[0.5, -1.0, 0.25]).unwrap();
        assert_eq!(q.values, vec![64, -127, 32]);
        assert!((q.scale - 1.0 / 127.0).abs() < 1e-9);
    }
}
