use std::sync::Mutex;

use sigmie::semantic::{Classification, EmbedInput, EmbeddingMode, EmbeddingProvider, Example, ProviderFuture};

use super::fakes::FakeEmbeddings;

#[tokio::test]
// PHP ClassificationTest::centroid_based_classification
async fn independent_examples_contribute_to_each_centroid() {
    let provider = FakeEmbeddings::new(384, 2, false);
    let mut classification = Classification::default();
    classification.labels(["accountant", "trainer", "sales"]).examples([
        Example::new("accountant", "financial reporting ledger tax"),
        Example::new("accountant", "bookkeeping gaap xero analysis"),
        Example::new("accountant", "senior accountant financial reporting"),
        Example::new("trainer", "coach trainer fitness personal training"),
        Example::new("trainer", "onboarding workshops instructional learning"),
        Example::new("sales", "account executive sales client retention"),
        Example::new("sales", "sales pipeline quota revenue experienced"),
    ]);
    for (label, input) in [
        ("accountant", "accountant bookkeeping reconciliation financial"),
        ("trainer", "trainer wellness coach strength training"),
        ("sales", "outside sales client acquisition sales quota"),
    ] {
        let result = classification.input(input).classify(&provider).await.unwrap();
        assert_eq!(result.label, label);
        assert!(result.confidence > 0.7);
    }
    assert!(provider.calls.lock().unwrap().iter().all(|call| call.inputs.len() <= 2));
}

#[tokio::test]
// PHP ClassificationTest::test_vector_scores"large finite vectors"
// PHP ClassificationTest::test_vector_scores"different dimensions"
// PHP ClassificationTest::test_no_eligible_examples"empty examples"
// PHP ClassificationTest::test_no_eligible_examples"no matching label"
// PHP ClassificationTest::test_no_eligible_examples"empty allowlist"
async fn classification_scores_only_eligible_examples_with_finite_confidence() {
    struct Fixed<'a> {
        vectors: &'a [&'a [f64]; 2],
        calls: Mutex<Vec<String>>,
    }
    impl EmbeddingProvider for Fixed<'_> {
        fn max_batch_size(&self) -> usize {
            1
        }
        fn embed_batch<'a>(&'a self, inputs: &'a [EmbedInput], _: EmbeddingMode) -> ProviderFuture<'a, Vec<Vec<f64>>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .extend(inputs.iter().map(|input| input.text().unwrap().to_owned()));
                Ok(inputs
                    .iter()
                    .map(|input| self.vectors[usize::from(input.text() == Some("query"))].to_vec())
                    .collect())
            })
        }
    }

    let adapter = Fixed {
        vectors: &[&[1e200, 0.], &[1e200, 1e200]],
        calls: Mutex::new(vec![]),
    };
    let mut plan = Classification::default();
    plan.input("query").examples([Example::new("pet", "example")]);
    let result = plan.classify(&adapter).await.unwrap();
    assert_eq!(result.label, "pet");
    assert!((result.confidence - 0.5_f64.sqrt()).abs() < 1e-12);
    assert_eq!(*adapter.calls.lock().unwrap(), ["example", "query"]);

    // #34: Mismatched query or cross-label centroid dimensions return SemanticError::Dimensions.
    let mismatch_query = Fixed {
        vectors: &[&[1.], &[1., 0.]],
        calls: Mutex::new(vec![]),
    };
    assert!(matches!(
        plan.classify(&mismatch_query).await,
        Err(sigmie::semantic::SemanticError::Dimensions(_))
    ));
    struct CrossLabelMismatch;
    impl EmbeddingProvider for CrossLabelMismatch {
        fn max_batch_size(&self) -> usize {
            4
        }
        fn embed_batch<'a>(&'a self, inputs: &'a [EmbedInput], _: EmbeddingMode) -> ProviderFuture<'a, Vec<Vec<f64>>> {
            Box::pin(async move {
                Ok(inputs
                    .iter()
                    .map(|input| match input.text() {
                        Some("a") => vec![1.0, 0.0],
                        _ => vec![1.0, 0.0, 0.0],
                    })
                    .collect())
            })
        }
    }
    let mut cross = Classification::default();
    cross
        .input("query")
        .examples([Example::new("first", "a"), Example::new("second", "b")]);
    assert!(matches!(
        cross.classify(&CrossLabelMismatch).await,
        Err(sigmie::semantic::SemanticError::Dimensions(_))
    ));
    let adapter = Fixed {
        vectors: &[&[1., 0.], &[1., 0.]],
        calls: Mutex::new(vec![]),
    };
    for (labels, examples) in [
        (vec!["pet"], vec![]),
        (vec!["other"], vec![Example::new("pet", "example")]),
        (vec![], vec![Example::new("pet", "example")]),
    ] {
        let mut plan = Classification::default();
        plan.input("query").labels(labels).examples(examples);
        assert!(plan.classify(&adapter).await.is_err());
    }
    assert!(adapter.calls.lock().unwrap().is_empty());
}
