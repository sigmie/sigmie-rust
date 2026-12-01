# Semantic search parity

The Rust port exposes semantic mappings, document embedding, vector pools, search requests, provider transports, reranking, recommendations and classification through `sigmie::semantic`. It shares vector math with `sigmie::vector`, search clauses with `sigmie::search`, and the engine client for recommendation retrieval.

## Reproduce

```bash
php parity/semantic/dump.php /home/nico/sigmie | diff - parity/semantic/queries.json
cargo test --offline --test semantic --test semantic_providers
SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9277 \
  cargo test --offline --test semantic \
  elasticsearch_executes_exact_ranking_image_knn_and_recommendations -- --ignored
```

The fixture comes from PHP request builders. It records full mapping and request bodies for Elasticsearch and OpenSearch. The Rust suite compares the entire `query`, `knn`, and `_embeddings` mapping values. It compares JSON integers and floats by numeric value.

The live check passed on Elasticsearch 9.1.3. It builds mappings through the regular index analysis builder, writes two documents with deterministic embeddings, runs exact dot-product ranking and a filtered image search, then retrieves recommendations with one seed. It deletes its disposable index after execution. It uses no paid provider calls.

## PHP cases mapped to Rust checks

Names below are PHPUnit method names. Some Rust checks cover several PHP methods with one equivalent fixture. The exact generated request comparisons go beyond those individual assertions.

| PHP file | Covered method names |
| --- | --- |
| `SemanticTest.php` | `test_unusable_vector_only_query_matches_nothing`, `test_unnamed_vector_mapping_uses_the_supplied_default_pool`, `test_numeric_boost_field_uses_the_value_inside_the_record`, `test_object_patch_clears_a_nested_combo_embedding`, `test_blank_semantic_values_skip_embedding`, `test_normalized_vectors_keep_their_direction_with_tiny_boosts`, `test_combo_reads_objects_from_flattened_fields`, `a_knn_num_candidates_stays_within_the_limit`, `test_knn_k_never_exceeds_the_candidate_limit`, `an_empty_field_list_skips_vector_queries`, `a_caller_vector_is_used_without_an_api_or_a_dimension`, `a_double_nested_semantic_field_embeds_every_value`, `clip_receives_each_gallery_image_at_accuracy_one`, `test_disabling_semantic_search_drops_previous_knn_matches`, `test_exact_dot_product_ranks_negative_unnormalized_vectors`, `test_exact_vector_search_applies_the_semantic_score_multiplier` |
| `EmbeddingsTest.php` | `embeddings_mapping`, `knn_filter`, `non_semantic_fields_excluded_from_embeddings_mapping`, `merge_batches_embeddings_across_documents`, `merge_chunks_when_docs_exceed_provider_batch_size`, `merge_skips_docs_that_already_have_embeddings` |
| `EmbeddingsStorageTest.php` | `embeddings_use_md5_keys_for_field_identification`, `stored_embeddings_are_normalized`, `average_strategy_produces_normalized_vectors_in_nested_fields` |
| `AiApisTest.php` | `test_cohere_search_pool_requests_query_embeddings`, `batch_embed_keeps_each_text_on_its_key_and_dimension`, `indexed_batch_vectors_follow_the_input_index`, `infinity_splits_image_requests_at_32`, `infinity_wraps_bare_image_bytes_in_a_data_uri`, `ada_native_width_omits_dimensions`, `test_provider_large_openai_batches_default_to_native_width`, `test_provider_openai_rejects_out_of_range_dimensions`, `test_provider_cohere_v5_requests_native_width`, `test_provider_voyage_fixed_width_models_omit_dimension`, `test_provider_voyage_omits_dimensions_outside_model_options`, `test_provider_partial_embedding_batches_are_rejected`, `test_provider_duplicate_embedding_indices_are_rejected`, `test_provider_decodes_packed_float_embeddings`, `test_openai_embedding_batches_respect_the_total_token_limit`, `test_voyage_embedding_batches_respect_the_model_token_limit`, `test_jina_reports_executor_failures_on_successful_http_responses`, `test_jina_returns_vectors_at_the_requested_width`, `test_provider_jina_uses_documented_http_gateway`, `test_provider_errors_keep_the_original_response`, `test_provider_rerank_batches_preserve_global_document_indices`, `test_voyage_rerank_batches_count_the_query_for_each_document` |
| `ImageSearchCorrectnessTest.php` | `test_an_image_url_with_non_ascii_characters_is_a_url`, `test_wrapped_base64_becomes_an_unwrapped_image_uri`, `test_image_data_uri_decodes_url_escapes_in_base64_payload`, `jina_sends_bare_base64_as_an_image_uri`, `fetch_image_content_accepts_short_wrapped_and_svg_sources`, `resize_keeps_a_one_pixel_side`, `resize_puts_transparent_pixels_on_white`, `a_data_url_may_carry_a_charset_parameter`, `a_mixed_clip_batch_keeps_text_modality` |
| `RerankerTest.php` | `test_custom_reranker_cannot_return_the_same_hit_twice`, `test_nested_numeric_rerank_field_reads_each_record`, `test_a_rerank_without_selected_fields_sends_the_whole_source`, `test_top_k_is_limited_to_the_number_of_hits_sent`, `test_zero_top_k_returns_no_hits_without_calling_the_provider`, `test_rerank_returns_the_highest_provider_scores_first`, `test_a_blank_query_leaves_hits_unchanged`, `test_semantic_reranked_hits_expose_both_scores`, `test_semantic_rerank_does_not_invent_scores_for_missing_results`, `test_legacy_rerank_reads_scalar_values_from_text_arrays`, `test_rerank_omits_null_inputs_and_keeps_hits_at_the_threshold`, `reranking_preserves_highlights_and_stored_fields`, `rerank_keeps_sort_and_matches` |
| `RecommendationsCorrectnessTest.php` | `test_a_zero_rank_window_returns_no_recommendations`, `test_changing_only_the_rrf_constant_keeps_the_default_candidate_window`, `make_uses_each_seed_vector_and_excludes_all_seed_ids`, `hits_sends_the_accuracy_7_vector`, `hits_excludes_a_seed_id_that_contains_a_quote`, `field_weights_do_not_scale_the_rrf_score`, `an_or_filter_still_excludes_the_seed_on_every_branch`, `test_seed_vectors_query_only_their_own_mapped_vector_fields`, `test_seed_exclusion_preserves_control_characters_in_ids`, `test_literal_dotted_embedding_in_recommendation_ranking`, `test_stale_seed_vectors_for_an_unmapped_field_match_nothing` |
| `RecommendationsTest.php` | `test_mmr_ignores_the_weight_of_fields_missing_from_every_seed`, `test_recommendations_return_the_source_without_stored_vectors` |
| `ClassificationTest.php` | `replaced_examples_drop_the_previous_label`, `a_numeric_label_stays_a_string`, `test_repeated_maximum_embeddings_have_finite_confidence`, `test_each_batch_contributes_to_the_label_centroid`, `test_only_allowed_labels_are_scored`, `test_missing_input_is_rejected_before_embedding_examples`, `test_an_incomplete_example_batch_does_not_build_a_centroid`, `test_no_eligible_examples` |

The PHP reference runs used `vendor/bin/phpunit --do-not-cache-result`. All 14 recommendation correctness and all 15 image correctness cases passed. Filters selected 25 API cases, 12 classification cases, 13 reranker cases and 12 semantic builder or processor cases. Those 91 executions validated the PHP reference in the current checkout. The table records the subset represented by corresponding Rust behavior checks.

## Remaining verification and differences

- OpenSearch mappings and search clauses match the PHP fixture. Live OpenSearch execution and live collapse, pagination and facet combinations remain unverified.
- Paid and self-hosted providers use mocked response bodies and loopback HTTP. Actual service responses and model availability remain unverified.
- The Rust document processor takes merged JSON and optional changed paths. The PHP collection layer separately handles fetching and merging stored source, patch-supplied embeddings, typed date and field validation, and automatic hooks.
- The Rust APIs use futures and typed inputs. PHP promise chaining, mixed or sparse PHP array keys, legacy duplicate embedding API classes, and the deprecated Mustache template builder remain outside this port.
- The Rust image helper uses the Rust image codecs. The JPEG resize test checks dimensions and white compositing. GD byte-for-byte output and the full PHP finfo format list differ. SVG input decoding works, while SVG resize requires a raster decoder.
- Reranker requests use equivalent YAML scalar and flow values. Field key order and quoting can differ from Symfony YAML output. PHP fake-provider scoring and call assertion helpers have no library equivalent.
