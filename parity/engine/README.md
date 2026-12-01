# Engine parity

The Rust client accepts JSON mapping and search bodies. It uses typed operations for bulk writes, document retrieval, and point-in-time scans.

The PHP reference is the working tree at `f2b6538c38faebe0141e8b621a18c536a38e097e` in the sibling Sigmie checkout. The tests below port named behaviors. They run the Rust client against a loopback HTTP server or disposable engines.

See [Index lifecycle parity](INDEX-LIFECYCLE.md) for generation creation, updates, rebuilds, and upstream coverage.

## Run

```bash
cargo test --offline --test engine_wire
SIGMIE_TEST_ELASTICSEARCH=http://127.0.0.1:9277 \
SIGMIE_TEST_OPENSEARCH=http://127.0.0.1:32778 \
cargo test --offline --test engine_live -- --ignored
```

Set the endpoint variables to disposable instances. The live tests create uniquely named indices and delete those exact indices after each test. The tests ran on Elasticsearch 9.1.3 and OpenSearch 3.2.0.

## Upstream cases

[Transport, resource, and lifecycle ledger](cases.tsv) records the verified Rust check or remaining gap for each of the 411 upstream cases. [API assertions](assertions.tsv) maps metadata and document checks. [PHP test harness cases](php-test-harness.tsv) record Composer, PHPUnit, ParaTest, and Carbon behavior. [Captured index definitions](index-definitions.jsonl) contains the mappings and settings produced by upstream case execution on a disposable Elasticsearch instance.

The test comments identify the Rust check for each PHP method below.

### AliveCollectionCorrectnessTest

- `test_bulk_delete_returns_false_for_a_missing_document`
- `test_bulk_delete_surfaces_an_item_failure_after_a_missing_document`
- `test_bulk_write_preserves_generated_id_when_a_replica_fails`
- `test_clear_refreshes_pending_writes_before_selecting_documents`
- `test_dot_only_ids_use_document_body_operations`
- `test_merge_batches_large_documents_and_reports_failures_across_batches`
- `test_merge_exposes_every_failed_item_with_its_status_and_id`
- `test_merge_retries_only_the_rejected_batch_on_a_smaller_server_limit`
- `test_multiget_preserves_literal_commas_in_field_names`

### AliveCollectionTest

- `test_clear_removes_writes_before_the_next_refresh`
- `test_document_update_accepts_dot_only_ids`

### HttpAddressedTest

- `a_cloud_id_keeps_the_elasticsearch_port`
- `test_create_for_cloud_rejects_a_missing_elasticsearch_id`
- `test_async_network_failure_retires_the_failed_node`
- `test_async_node_selection_failure_rejects_the_promise`
- `test_async_transfer_error_preserves_its_cause_and_keeps_the_node`
- `test_host_scheme_is_case_insensitive`
- `test_shared_handler_keeps_network_errors_on_their_own_client`
- `test_spaces_between_hosts_do_not_change_the_nodes`
- `test_a_rollover_with_unmet_conditions_returns_its_status`
- `test_an_unfollowed_redirect_is_a_failed_request`
- `test_audit_date_math_slash_stays_inside_the_index_path_segment`
- `test_audit_index_head_distinguishes_a_cluster_error_from_a_missing_index`
- `test_bulk_alias_action_exposes_the_action_error`
- `test_bulk_errors_filtered_to_item_reasons_raise_the_item_error`
- `test_direct_search_rejects_partial_hits`
- `test_index_creation_reports_active_shard_timeout`
- `test_json_search_rejects_a_truncated_success_response`
- `test_multi_get_keeps_sources_when_found_is_filtered_out`
- `test_multi_search_rejects_partial_hits`
- `test_pipeline_id_with_a_slash_stays_in_one_path_segment`
- `test_response_reports_invalid_gzip`
- `test_search_reads_an_encoded_gzip_response`
- `test_search_template_save_reports_missing_acknowledgement`
- `test_serializing_http_hits_preserves_numeric_search_metadata_keys`
- `test_sync_reindex_reports_a_timed_out_copy`
- `test_template_api_sends_empty_parameters_as_an_object`
- `test_unsigned_long_sort_values_preserve_every_digit`
- `test_unsuccessful_opensearch_pit_close_is_reported`
- `test_update_by_query_reports_conflicts_without_item_errors`

### HttpTest

- `create_for_cloud_returns_sigmie_instance`
- `create_for_serverless_returns_sigmie_instance`

### IndexActionsTest

- `index_exists`
- `test_audit_index_collection_uses_the_filtered_alias`
- `test_audit_index_lookup_with_no_wildcard_matches_returns_null`

### IndexAddressedTest

- `test_audit_index_create_rejects_missing_acknowledgement`

### MultiSearchTest

- `test_empty_raw_query_matches_all_documents`

### SearchCorrectnessTest

- `test_a_short_pit_page_finishes_the_scan`
- `test_empty_multi_search_returns_no_results_without_sending_a_request`
- `test_failed_pit_close_preserves_the_search_error`
- `test_failed_pit_open_stops_before_searching`
- `test_formatted_hit_sources_keep_numeric_field_names`
- `test_lazy_query_uses_the_supplied_snapshot`
- `test_multi_search_surfaces_a_failed_new_search_item`
- `test_opensearch_collapsed_scan_seeks_by_group`
- `test_pit_multi_search_omits_the_index`
- `test_pit_search_uses_the_cluster_endpoint`
- `test_source_paths_try_shorter_prefixes_when_the_leaf_is_absent`

The [collection write tests](../collection/README.md) cover validation, embeddings, source-aware patches and lifecycle hooks.

The [in-memory collection module](../../src/collection.rs) handles grouping, keying, and sparse conversions. [Collection parity](../collection/README.md#in-memory-collections)

## Remaining differences

See [search parity](../search/README.md) for search response and formatter coverage.
The [engine case ledger](cases.tsv) records the verified Rust checks and PHP-specific APIs. The client accepts a configured reqwest redirect policy. `with_http_errors(true)` reports HTTP failures before engine response decoding, including a 404 from an existence check.

Bulk results expose a generated ID and physical index in returned metadata. If a later batch fails, `Error::BulkInterrupted` retains earlier item results. A point-in-time scan closes its own snapshot when it finishes or when the callback breaks. Dropping an in-flight future leaves expiry to the engine's keep-alive.
