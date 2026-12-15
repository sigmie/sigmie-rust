//! Numeric operations on ordered embedding components.
use std::fmt;

#[derive(Debug, PartialEq, Eq)]
pub struct DimensionMismatch;

impl fmt::Display for DimensionMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Cannot average vectors of different dimensions.")
    }
}

impl std::error::Error for DimensionMismatch {}

fn peak(values: &[f64]) -> f64 {
    values.iter().map(|x| x.abs()).fold(0.0, f64::max)
}

fn norm(values: &[f64]) -> f64 {
    values.iter().map(|x| x * x).sum::<f64>().sqrt()
}

pub fn normalize(vector: &[f64]) -> Vec<f64> {
    if vector.iter().any(|x| !x.is_finite()) {
        return vec![0.0; vector.len()];
    }
    let peak = peak(vector);
    if peak == 0.0 {
        return vector.to_vec();
    }
    let mut scaled: Vec<_> = vector.iter().map(|x| x / peak).collect();
    let length = norm(&scaled);
    for x in &mut scaled {
        *x /= length;
    }
    scaled
}

pub fn is_normalized(vector: &[f64], tolerance: f64) -> bool {
    (norm(vector) - 1.0).abs() <= tolerance
}

pub fn scale(vector: &[f64], factor: f64) -> Vec<f64> {
    vector.iter().map(|x| x * factor).collect()
}

pub fn average(vectors: &[&[f64]]) -> Result<Vec<f64>, DimensionMismatch> {
    let Some(first) = vectors.first() else {
        return Ok(Vec::new());
    };
    if vectors.iter().any(|v| v.len() != first.len()) {
        return Err(DimensionMismatch);
    }
    let count = vectors.len() as f64;
    Ok((0..first.len())
        .map(|i| {
            let mut sum = 0.0_f64;
            let mut correction = 0.0;
            for v in vectors {
                let value = v[i];
                let next = sum + value;
                if next.is_finite() {
                    correction += if sum.abs() >= value.abs() {
                        (sum - next) + value
                    } else {
                        (value - next) + sum
                    };
                }
                sum = next;
            }
            let total = sum + correction;
            if total.is_finite() {
                return total / count;
            }
            // The intermediate sum can overflow even though the mean fits.
            let peak = vectors.iter().map(|v| v[i].abs()).fold(0.0, f64::max);
            (vectors.iter().map(|v| v[i] / peak).sum::<f64>() / count) * peak
        })
        .collect())
}

pub fn centroid(vectors: &[&[f64]]) -> Result<Vec<f64>, DimensionMismatch> {
    Ok(normalize(&average(vectors)?))
}

pub fn cosine_similarity(a: &[f64], b: &[f64]) -> f64 {
    if a.len() != b.len() || a.iter().any(|x| !x.is_finite()) || b.iter().any(|x| !x.is_finite()) {
        return 0.0;
    }
    let (pa, pb) = (peak(a), peak(b));
    if pa == 0.0 || pb == 0.0 {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    let (mut dot, mut aa, mut bb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (x / pa, y / pb);
        dot += x * y;
        aa += x * x;
        bb += y * y;
    }
    (dot / (aa.sqrt() * bb.sqrt())).clamp(-1.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    // VectorNormalizationTest.php
    #[test]
    fn normalizes_vector_to_unit_length() {
        let v = normalize(&[3., 4., 0.]);
        assert_eq!(v, [0.6, 0.8, 0.]);
        assert!(is_normalized(&v, 0.0001));
    }
    #[test]
    fn handles_already_normalized_vector() {
        for (got, expected) in normalize(&[0.6, 0.8, 0.]).iter().zip([0.6, 0.8, 0.]) {
            assert!((got - expected).abs() <= 0.0001);
        }
    }
    #[test]
    fn handles_zero_vector() {
        assert_eq!(normalize(&[0.; 3]), [0.; 3]);
    }
    #[test]
    fn detects_normalized_vectors() {
        assert!(is_normalized(&[0.6, 0.8, 0.], 0.0001));
        assert!(!is_normalized(&[3., 4., 0.], 0.0001));
    }
    #[test]
    fn normalizes_high_dimensional_vector() {
        let v = normalize(&[1.; 256]);
        assert_eq!(v, [0.0625; 256]);
        assert!(is_normalized(&v, 0.0001));
    }
    // VectorStrategyNormalizationTest.php
    #[test]
    fn test_average_rejects_inconsistent_example_widths() {
        assert_eq!(average(&[&[1., 1.], &[1.]]), Err(DimensionMismatch));
    }
    #[test]
    fn test_average_keeps_small_components_after_cancellation() {
        assert_eq!(average(&[&[1e16, 0.], &[3., 3.], &[-1e16, 0.]]).unwrap(), [1., 1.]);
    }
    #[test]
    fn test_normalization_at_float_limits() {
        for x in [f64::MAX, f64::from_bits(1)] {
            for y in normalize(&[x, x]) {
                assert!((y - 0.5_f64.sqrt()).abs() < 1e-12);
            }
        }
    }
    #[test]
    fn test_centroid_of_repeated_maximum_components() {
        assert_eq!(centroid(&[&[f64::MAX, 0.][..]; 3]).unwrap(), [1., 0.]);
    }
    #[test]
    fn identical_finite_vectors_have_cosine_one() {
        let v = [1e200, 1e200];
        assert_eq!(cosine_similarity(&v, &v), 1.);
        assert!(is_normalized(&normalize(&v), 1e-12));
        for x in normalize(&v) {
            assert!((x - 0.5_f64.sqrt()).abs() < 1e-12);
        }
    }
    #[test]
    fn a_cosine_pairs_components_in_order() {
        assert!((cosine_similarity(&[1., 0.], &[1., 1.]) - 0.5_f64.sqrt()).abs() < 1e-12);
    }
    #[test]
    fn an_exact_unit_vector_is_normalized_at_zero_tolerance() {
        assert!(is_normalized(&[1., 0.], 0.));
    }
    #[test]
    fn cosine_similarity_stays_in_its_documented_range() {
        assert!(cosine_similarity(&[1., 0.01], &[2., 0.02]) <= 1.);
        assert!(cosine_similarity(&[1., 0.01], &[-2., -0.02]) >= -1.);
    }
    #[test]
    fn non_finite_components_do_not_produce_nan_in_normalize_or_cosine() {
        assert_eq!(normalize(&[f64::INFINITY, 1.0]), [0.0, 0.0]);
        assert_eq!(normalize(&[f64::NEG_INFINITY, 0.0]), [0.0, 0.0]);
        assert_eq!(normalize(&[f64::NAN, 0.0]), [0.0, 0.0]);
        assert_eq!(normalize(&[f64::NAN, 1.0]), [0.0, 0.0]);
        assert_eq!(cosine_similarity(&[f64::INFINITY, 1.0], &[1.0, 1.0]), 0.0);
        assert_eq!(cosine_similarity(&[f64::INFINITY, 1.0], &[f64::INFINITY, 1.0]), 0.0);
        assert_eq!(cosine_similarity(&[f64::NAN, 0.0], &[1.0, 0.0]), 0.0);
        assert_eq!(cosine_similarity(&[f64::NAN, 1.0], &[1.0, 1.0]), 0.0);
    }
}
