# Remaining search parity cases

The two-column ledger records verified Rust tests. This list contains upstream cases with outstanding assertions after the search contract replay.

## Parser and facet edge cases

- `SearchCorrectnessTest::test_facet_ignores_its_grouped_predicates_in_negations_and_alternatives`
- `SearchCorrectnessTest::test_nested_facet_selections_use_the_child_fields_logic`
- `SearchCorrectnessTest::test_id_exact_filters_use_the_types_filter_field`
- `SearchCorrectnessTest::test_filters_resolve_the_mapped_timestamp_field`
- `SearchCorrectnessTest::test_geo_sort_preserves_points_named_like_options`
- `SearchCorrectnessTest::test_a_nested_facet_evaluates_alternatives_in_their_common_parent`
- `SearchCorrectnessTest::test_nested_facet_filters_the_selected_items_inside_explicit_braces`
- `SearchCorrectnessTest::test_sort_parser_accepts_an_explicit_document_order`
- `SearchCorrectnessTest::test_inclusive_range_accepts_an_empty_quoted_keyword_bound`
- `SearchCorrectnessTest::test_range_operator_parser_resets_its_errors_for_each_input`
- `SearchCorrectnessTest::test_facet_filter_keeps_repeated_negation_on_its_field`
- `SearchCorrectnessTest::test_geo_sort_option_names_keep_the_reference_point`
- `SearchCorrectnessTest::test_the_facet_search_keeps_the_inner_hit_names_of_the_main_search`
- `SearchCorrectnessTest::test_date_range_accepts_custom_and_php_date_bounds`
- `SearchCorrectnessTest::test_filtered_knn_clauses_remain_a_list`
- `SearchCorrectnessTest::test_contract_parsers_accept_a_named_string`
- `SearchCorrectnessTest::test_mapped_emoji_field_is_filterable`
- `SearchCorrectnessTest::test_empty_keyword_range_endpoint_is_a_bound`
- `SearchCorrectnessTest::test_timestamp_after_a_quoted_range_bound_is_one_clause`
- `SearchCorrectnessTest::test_custom_facet_receives_the_complete_parameter`
- `SearchCorrectnessTest::test_unicode_sort_separators_preserve_field_order`
- `SearchCorrectnessTest::test_unicode_filter_whitespace_preserves_quoted_values`
- `SearchCorrectnessTest::test_unicode_facet_whitespace_separates_clauses`
- `SearchCorrectnessTest::test_price_facets_distinguish_null_bounds_from_zero`
- `SearchCorrectnessTest::lenient_facets_report_both_filter_and_facet_validation_errors`
- `SearchCorrectnessTest::json_reads_a_facet_map`
- `SearchCorrectnessTest::facets_keep_the_query_filter_errors`
- `SearchCorrectnessTest::regular_filter_after_facet_keeps_its_term`
- `SearchCorrectnessTest::logical_operator_names_are_valid_filter_fields`
- `SearchCorrectnessTest::sorts_keep_nested_path_zero`
- `SearchCorrectnessTest::test_geo_sort_resolves_a_relative_field_to_its_full_path`
- `SearchCorrectnessTest::test_geo_sort_on_a_field_named_nested_uses_a_coordinate_array`
- `SearchCorrectnessTest::malformed_sort_clause_is_rejected"unknown direction"`
- `SearchCorrectnessTest::malformed_sort_clause_is_rejected"empty direction"`
- `SearchCorrectnessTest::malformed_sort_clause_is_rejected"extra field option"`
- `SearchCorrectnessTest::malformed_sort_clause_is_rejected"extra geo option"`
- `SearchCorrectnessTest::malformed_sort_clause_is_rejected"geo prefix"`
- `SearchCorrectnessTest::test_sparse_sort_clauses_keep_their_order_and_numeric_field_names`
- `SearchCorrectnessTest::test_a_keyed_sort_followed_by_a_bare_field_stays_two_clauses`
- `SearchCorrectnessTest::a_raw_query_sort_named_zero_stays_on_the_multi_search_line`
- `SearchCorrectnessTest::a_nested_filter_inside_path_zero_uses_the_full_child_path`
- `SearchCorrectnessTest::facet_filter_groups_a_numeric_field_name`
- `SearchCorrectnessTest::facet_filter_recognizes_operators_only_between_clauses`
- `SearchCorrectnessTest::facet_filter_keeps_spaces_in_lists_and_newlines_in_values`
- `SearchCorrectnessTest::test_field_sort_accepts_default_options`
- `SearchCorrectnessTest::a_filter_value_that_looks_like_a_size_tag_is_returned`
- `SearchCorrectnessTest::a_facet_term_named_zero_stays_in_the_json`
- `SearchCorrectnessTest::a_tags_facet_returns_value_counts`
- `SearchCorrectnessTest::test_empty_price_range_keeps_null_extrema`
- `SearchCorrectnessTest::test_sort_rejects_invalid_utf8`
- `SearchCorrectnessTest::test_facet_reports_the_unparseable_selection`
- `SearchCorrectnessTest::test_relative_filter_fields_use_the_parent_path`
- `SearchCorrectnessTest::test_numeric_ranges_reject_date_math`
- `SearchCorrectnessTest::test_unknown_boolean_filter_has_no_query`
- `SearchCorrectnessTest::test_nested_alternatives_share_the_parent_facet_scope`

## Low-level request and mapping contracts

- `SearchCorrectnessTest::test_name_primary_match_uses_the_restored_search_analyzer`
- `SearchCorrectnessTest::test_name_queries_target_only_mapped_prefix_fields`
- `SearchCorrectnessTest::test_restored_name_prefix_without_an_analyzer_uses_the_default`
- `SearchCorrectnessTest::test_unquoted_padded_epoch_milliseconds_remain_a_number`
- `SearchCorrectnessTest::test_highlight_field_options_encode_as_objects`
- `SearchCorrectnessTest::test_ordered_highlight_fields_reach_elasticsearch_in_order`
- `SearchCorrectnessTest::test_contract_search_builders_accept_named_properties`
- `SearchCorrectnessTest::test_multi_search_preserves_a_match_all_raw_query`
- `SearchCorrectnessTest::test_set_processor_keeps_weighted_completion_values`
- `SearchCorrectnessTest::test_named_pool_seed_stays_with_its_model`
- `SearchCorrectnessTest::test_custom_multi_search_result_retains_its_scalar_value`
- `SearchCorrectnessTest::test_raw_retriever_omits_conflicting_search_defaults`
- `SearchCorrectnessTest::test_explicit_ordered_highlight_objects_normalize_empty_options`
- `SearchCorrectnessTest::autocomplete_pipeline_description_zero_is_sent`
- `SearchCorrectnessTest::pipeline_simulate_keeps_the_path_slash`
- `SearchCorrectnessTest::test_geo_clauses_accept_coordinates_in_exponent_notation`
- `SearchCorrectnessTest::test_script_and_runtime_fields_encode_named_maps`
- `SearchCorrectnessTest::a_query_string_default_keeps_a_literal_dollar`
- `SearchCorrectnessTest::an_integer_search_total_is_the_count`
- `SearchCorrectnessTest::reused_multi_search_reports_the_latest_http_failure`
- `SearchCorrectnessTest::test_scalar_raw_query_preserves_original_text`
- `SearchCorrectnessTest::test_raw_query_keeps_lists_of_term_objects`
- `SearchCorrectnessTest::test_highlight_field_zero_accepts_multiple_or_reserved_options`
- `SearchCorrectnessTest::test_invalid_list_item_matches_nothing`
- `SearchCorrectnessTest::test_invalid_alternative_uses_root_scope`

## Semantic, embedding and ranking contracts

- `SearchCorrectnessTest::test_image_without_a_searchable_vector_matches_nothing`
- `SearchCorrectnessTest::test_embedding_requests_respect_the_query_dimension`
- `SearchCorrectnessTest::test_group_expansion_receives_the_vector_query`
- `SearchCorrectnessTest::test_caller_vector_is_normalized_for_dot_product_search`
- `SearchCorrectnessTest::test_generated_embeddings_respect_the_requested_dimension`
- `SearchCorrectnessTest::test_named_vector_queries_only_contact_the_selected_provider`
- `SearchCorrectnessTest::test_paginated_hybrid_ranks_the_same_candidates_on_each_page`
- `SearchCorrectnessTest::test_semantic_cursor_keeps_neighbors_beyond_the_page`
- `SearchCorrectnessTest::test_selected_facet_filters_vector_candidates`
- `SearchCorrectnessTest::test_query_vector_pool_uses_voyage_query_embeddings`
- `SearchCorrectnessTest::test_scoped_query_uses_the_unnamed_vector_pool`
- `SearchCorrectnessTest::test_rrf_applies_positional_weights_to_named_rankings`
- `SearchCorrectnessTest::test_non_latin_text_produces_distinct_fake_embeddings`
- `SearchCorrectnessTest::test_fake_rerank_matches_non_latin_query_tokens`
- `SearchCorrectnessTest::test_rerank_preserves_objects_selected_inside_a_list`
- `SearchCorrectnessTest::test_a_rerank_payload_keeps_explicit_null_fields`
- `SearchCorrectnessTest::test_a_rerank_payload_keeps_a_field_named_zero`
- `SearchCorrectnessTest::test_a_rerank_hit_preserves_null_index_and_index_zero`
- `SearchCorrectnessTest::test_replacing_an_embedding_api_discards_its_cached_vectors`
- `SearchCorrectnessTest::test_semantic_field_weight_scales_its_own_clause`
- `SearchCorrectnessTest::test_elasticsearch_semantic_search_uses_a_knn_safe_highlighter`
- `SearchCorrectnessTest::test_semantic_field_scope_uses_exact_names`
- `SearchCorrectnessTest::test_provider_query_normalization_follows_each_field`
- `SearchCorrectnessTest::test_supplied_vector_does_not_search_other_dimensions_in_a_warm_pool`
- `SearchCorrectnessTest::test_keyword_disabling_excludes_match_all_from_a_vector_only_search`
- `SearchCorrectnessTest::test_a_query_field_scope_can_target_a_semantic_field_outside_default_fields`
- `SearchCorrectnessTest::test_a_scoped_image_query_does_not_send_an_image_to_a_text_provider`
- `SearchCorrectnessTest::test_search_uses_an_embedding_provider_named_zero`
- `SearchCorrectnessTest::test_rrf_keeps_documents_with_the_same_id_in_different_indices`
- `SearchCorrectnessTest::a_lazy_vector_window_uses_the_chunk_and_leaves_page_settings_intact`
- `SearchCorrectnessTest::rrf_uses_list_position_for_keyed_hits`
- `SearchCorrectnessTest::raw_reranked_hits_keep_nested_matches`
- `SearchCorrectnessTest::rrf_keeps_hit_id_zero`
- `SearchCorrectnessTest::rrf_writes_the_fusion_score_on_array_and_object_hits`
- `SearchCorrectnessTest::rerank_calls_the_api_for_query_zero`
- `SearchCorrectnessTest::a_multi_search_keeps_semantic_mode`
- `SearchCorrectnessTest::mmr_reads_an_accuracy_7_vector`
- `SearchCorrectnessTest::semantic_score_multiplier_scales_the_vector_clause`
- `SearchCorrectnessTest::a_rerank_payload_reads_a_dotted_field`
- `SearchCorrectnessTest::mmr_diversifies_a_field_named_zero`
- `SearchCorrectnessTest::a_negative_mmr_similarity_enters_the_formula`
- `SearchCorrectnessTest::an_mmr_score_uses_every_stored_vector`
- `SearchCorrectnessTest::a_semantic_page_keeps_the_same_neighbors`
- `SearchCorrectnessTest::test_a_raw_reranked_hit_preserves_both_scores`
- `SearchCorrectnessTest::test_reranking_a_hit_with_an_omitted_index_preserves_its_id`
- `SearchCorrectnessTest::test_knn_without_a_lexical_query_only_matches_neighbors`
- `SearchCorrectnessTest::a_rerank_hit_without_an_index_is_returned`
- `SearchCorrectnessTest::a_rerank_index_follows_the_payload_order`
- `SearchCorrectnessTest::test_mmr_compares_vectors_with_matching_dimensions`
- `SearchCorrectnessTest::test_exact_vector_search_quotes_the_field_path`
- `SearchCorrectnessTest::test_mmr_compares_vectors_within_their_embedding_space`
- `SearchCorrectnessTest::test_literal_dotted_rerank_source_in_list`
- `SearchCorrectnessTest::test_rerank_selects_dotted_object_keys_inside_lists`
- `SearchCorrectnessTest::test_semantic_field_without_an_api_omits_knn`
- `SearchCorrectnessTest::test_seeding_a_registered_api_preserves_vector_magnitude`
- `SearchCorrectnessTest::test_empty_stored_vectors_yield_no_candidates`
- `SearchCorrectnessTest::test_embedding_batch_must_return_the_requested_text`
- `SearchTest::test_paginated_vector_search_keeps_scores_from_every_query_vector`
- `SearchTest::test_blank_text_inputs_do_not_add_unmatched_hybrid_hits`
- `SearchTest::test_image_only_search_returns_only_vector_matches`
- `SearchTest::test_document_boost_scales_the_combined_hybrid_score`
- `SearchTest::test_collapsed_hybrid_inner_hits_keep_the_minimum_score`
- `SearchTest::test_vector_only_search_can_request_no_hits`
- `SearchTest::semantic_search_uses_seeded_vector_pool_and_returns_elasticsearch_hits`
- `SearchTest::quantized_semantic_fields_retrieve_the_nearest_document`
- `SearchTest::semantic_search_without_embedding_api_falls_back_to_elasticsearch_keyword_hits`
- `SearchTest::direct_query_string_vector_searches_elasticsearch_semantic_field`
- `SearchTest::semantic_search_scoped_to_non_vector_field_returns_sorted_elasticsearch_hits`

## Cursor, error and snapshot lifecycle

- `SearchCorrectnessTest::test_lazy_scan_propagates_a_failed_page_response`
- `SearchCorrectnessTest::test_reused_lazy_search_keeps_minimum_score_inside_collapse`
- `SearchCorrectnessTest::test_analytics_queries_are_skipped_by_lazy_iteration`

## Response adapters and document contracts

- `SearchCorrectnessTest::test_raw_formatter_hits_reject_a_timed_out_response`
- `SearchCorrectnessTest::test_multi_search_formats_each_search_response_slice`
- `SearchCorrectnessTest::test_analytics_batch_returns_requested_hit_rows`
- `SearchCorrectnessTest::test_contract_search_returns_the_formatter_produced_by_its_setters`
- `SearchCorrectnessTest::test_contract_formatter_can_format_a_search_response`
- `SearchCorrectnessTest::test_pipeline_simulation_serializes_document_sources_as_objects`
- `SearchCorrectnessTest::test_multi_search_formatter_propagates_a_request_level_error`
- `SearchCorrectnessTest::test_infinite_scores_survive_hydration_and_json_encoding`
- `SearchCorrectnessTest::test_serialized_document_sources_retain_numeric_field_names`
- `SearchCorrectnessTest::test_multi_search_does_not_turn_a_failed_query_into_empty_hits`
- `SearchCorrectnessTest::test_context_keeps_selected_null_fields`
- `SearchCorrectnessTest::hits_accept_a_null_source`
- `SearchCorrectnessTest::test_a_serialized_zero_match_path_can_be_read_as_a_hit`
- `SearchCorrectnessTest::test_index_boost_preserves_a_numeric_index_name`
- `SearchCorrectnessTest::a_replaced_multisearch_body_is_formatted`
- `SearchCorrectnessTest::a_price_histogram_lower_bound_stays_in_the_json`
- `SearchCorrectnessTest::format_without_errors_returns_an_empty_list`
- `SearchCorrectnessTest::test_empty_context_is_a_field_object`

## Partial contracts

- `SearchCorrectnessTest::test_multisearch_accepts_a_connection_implementing_the_contract` The request is covered. PHP connection-interface substitution has no corresponding assertion.
- `SearchCorrectnessTest::test_multisearch_hit_access_works_with_a_format_only_formatter` The default formatted hits are covered. A custom format-only formatter is unported.
- `SearchCorrectnessTest::test_contract_search_hits_work_with_a_format_only_formatter` The default formatted hits are covered. A custom format-only formatter is unported.
- `SearchCorrectnessTest::test_lazy_starts_fresh_after_visiting_a_page` The offset request is covered. Reusing the same paged builder for a fresh scan is unverified.
- `SearchCorrectnessTest::test_hits_without_stored_ids_are_readable` Formatted results retain missing IDs. Hydration and reranking of the same anonymous hit still lack an end-to-end assertion.
- `SearchCorrectnessTest::test_serializing_hits_preserves_their_search_metadata` Original formatted metadata is covered. Explicit reranked serialization is outstanding.
- `SearchCorrectnessTest::test_untracked_hit_totals_stay_unknown` The formatter and multi-search preserve unknown totals. Low-level untracked totals remain unverified.
- `SearchCorrectnessTest::test_semantic_queries_disappear_when_semantic_search_is_disabled` The lexical request is covered. The before/after pair with semantic ranking still needs an assertion.
- `SearchCorrectnessTest::test_default_rerank_query_uses_the_first_nonblank_search_input` The result retains the query strings. Selecting a default reranker query needs an assertion.
- `SearchCorrectnessTest::test_raw_formatter_still_supports_search_hits` The compiled request is covered. A custom raw formatter is unported.
- `SearchCorrectnessTest::standalone_search_surfaces_a_failed_multi_search_item` The compiled request is covered. Standalone search uses a single engine request.
- `SearchCorrectnessTest::search_results_keep_their_own_formatter_and_context"default"` Independent input and formatted output are covered. PHP formatter-context ownership is not exercised by these fixtures.
- `SearchCorrectnessTest::search_results_keep_their_own_formatter_and_context"custom"` Independent input and formatted output are covered. Mutable custom formatter reuse is unported.
- `SearchCorrectnessTest::lazy_keeps_inner_hit_matches` The compiled request is covered. This case also exercises the lazy raw-query iterator.
- `SearchCorrectnessTest::lazy_search_keeps_its_inner_hits_limit_when_the_builder_is_reused` The compiled request is covered. Duplicate concurrent iterators from the same builder still need a dedicated assertion.
- `SearchTest::search_response_helpers_reflect_elasticsearch_results` Formatted hits and page metadata are covered. Response-level provider lookup and reranking are outstanding.
- `SearchTest::search_response_rerank_validation_is_backed_by_elasticsearch_results` Live results are covered. Response-level rejection of an invalid reranking API is outstanding.
- `SearchTest::hits_expose_matches_per_nested_path` Nested item lookup, totals and missing paths are covered. Reranked hit lookup and requested-key iteration order are outstanding.
- `SearchTest::new_search_without_properties_guard_paths_are_backed_by_elasticsearch_hits` The live hit is covered. The PHP test also calls protected embedding-pool methods.
- `SearchTest::hit_serialization_paths_are_backed_by_elasticsearch_hits` Live hit data is covered. Constructing and serializing a reranked hit is separate.

## Template source and runtime parameters

- `SearchCorrectnessTest::a_template_default_keeps_a_unicode_character`
- `SearchCorrectnessTest::test_each_query_template_placeholder_keeps_its_default`
- `SearchCorrectnessTest::test_unterminated_template_marker_remains_literal`
