use crate::error::{Error, Result};

/// A unit-length vector with only finite numbers.
#[derive(Debug, Clone, PartialEq)]
pub struct Embedding(Vec<f32>);

impl Embedding {
    /// Normalises `raw` to unit length. Fails if it is empty, not finite, or all zeros.
    pub fn from_raw(raw: Vec<f32>) -> Result<Self> {
        if raw.is_empty() || raw.iter().any(|v| !v.is_finite()) {
            return Err(Error::BadEmbedding);
        }
        // Sum in f64 so a long vector does not lose precision.
        let norm = raw
            .iter()
            .map(|&v| f64::from(v).powi(2))
            .sum::<f64>()
            .sqrt();
        if !norm.is_finite() || norm < 1e-12 {
            return Err(Error::BadEmbedding);
        }
        Ok(Self(
            raw.iter().map(|&v| (f64::from(v) / norm) as f32).collect(),
        ))
    }

    pub fn as_slice(&self) -> &[f32] {
        &self.0
    }

    pub fn dim(&self) -> usize {
        self.0.len()
    }

    /// Cosine similarity, which is the dot product because both are unit length.
    /// Vectors of different length give 0.
    pub fn similarity(&self, other: &Embedding) -> f32 {
        if self.0.len() != other.0.len() {
            return 0.0;
        }
        self.0.iter().zip(&other.0).map(|(a, b)| a * b).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises_and_compares() {
        let a = Embedding::from_raw(vec![3.0, 4.0]).unwrap();
        assert!((a.as_slice()[0] - 0.6).abs() < 1e-6);
        assert!((a.similarity(&a) - 1.0).abs() < 1e-6);
        let b = Embedding::from_raw(vec![-4.0, 3.0]).unwrap();
        assert!(a.similarity(&b).abs() < 1e-6);
    }

    #[test]
    fn rejects_bad_vectors() {
        assert!(Embedding::from_raw(vec![]).is_err());
        assert!(Embedding::from_raw(vec![0.0, 0.0]).is_err());
        assert!(Embedding::from_raw(vec![f32::NAN, 1.0]).is_err());
        assert!(Embedding::from_raw(vec![f32::INFINITY, 1.0]).is_err());
    }
}
