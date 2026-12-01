# Index lifecycle parity

The Rust lifecycle uses the index settings and mappings sent to Elasticsearch or
OpenSearch. `IndexDefinition::matches` compares the requested settings and mapping
with physical index metadata. It ignores settings the definition omits and strips
generation bookkeeping from the mapping comparison.

| Operation | Rust API |
| --- | --- |
| Resolve one physical index | `Client::resolve_index` |
| Create a generation or return the existing alias target | `Client::create_managed_index_if_absent` |
| Delete the current managed generation | `ManagedIndex::delete` |
| Create a generation or copy the existing documents | `Client::upsert_index` |
| Copy documents and optionally rename the alias | `ManagedIndex::update`, `ManagedIndex::update_as` |
| Start, serialize, and resume a copy | `ManagedIndex::start_update`, `IndexUpdateTask::pack`, `IndexUpdateTask::unpack` |
| Fill and promote a generation from original documents | `Client::rebuild_index`, `Client::start_rebuild`, `Client::rebuilding` |

Automatic copies acquire a source write block, refresh the source, and preserve
routing and external versions. Alias cutover requires the live alias and the
attempt's hidden markers. It preserves compatible filters and routing. A
retirement marker identifies the source after cutover, so a retry skips a
replacement index with the same name.

Retirement reads the index metadata before sending a delete by physical name.
Cluster administrators need to coordinate any out-of-band recreation of a
physical index during that interval. Keep the synchronous update handle to
retry interrupted retirement. Persist asynchronous updates using `pack`.
`rebuilding` finds pending manual rebuilds while their pending alias exists.

Physical generations use a UTC timestamp with microsecond precision. Long and
mixed-case aliases use PHP's SHA-256 prefix. The process clock allocates unique
timestamps within a process. The engine rejects a conflicting physical name
from a different process.

Serverless setting omission has HTTP fixture coverage. The live suite uses
disposable Elasticsearch and OpenSearch clusters. It exercises index names
under a unique test prefix and deletes them individually. See [Run](README.md#run).

Rebuild hook alias names are verified through the [collection hook contract](../collection/cases.tsv).

## Exact upstream cases still open

The lists below cover methods without a named direct Rust assertion in
`tests/engine_wire.rs`, `tests/engine_live.rs`, or the generation unit test.
Some cases exercise the PHP fluent schema, analysis, hooks, and typed wrapper
APIs. The Rust engine accepts the resulting JSON, and those PHP API behaviors
remain open. Lifecycle cases in this list include fault injection variants
whose general mechanism is covered by another test.

### IndexUpdateTest

- `test_lifecycle_sync_update_rejects_a_superseded_destination`
- `test_lifecycle_rebuild_reports_the_fill_error_if_abort_fails`
- `test_lifecycle_sync_cleanup_retry_cannot_delete_a_replacement_index`
- `test_lifecycle_rebuild_compares_numeric_index_names_as_strings`
- `test_rebuild_resumes_aliases_that_need_a_different_physical_name`
- `test_empty_search_synonyms_clear_the_rules_on_a_synonym_field`
- `test_update_combines_raw_normalizers_with_the_requested_default_analyzer`
- `test_last_setting_wins_across_prefixed_and_unprefixed_names`
- `test_hidden_rebuild_can_be_resumed`
- `test_a_retried_finish_never_promotes_the_index_of_a_crashed_rebuild`
- `test_lifecycle_update_does_not_copy_after_a_failed_source_refresh`
- `test_lifecycle_async_start_failure_restores_writes_after_refreshing`
- `test_task_polling_surfaces_async_reindex_failures_and_restores_writes`
- `test_lifecycle_failed_async_result_keeps_source_live_and_writable`
- `test_lifecycle_abort_can_retry_a_failed_delete`
- `test_lifecycle_wait_does_not_spend_all_attempts_before_the_task_can_finish`
- `test_lifecycle_does_not_promote_before_destination_settings_are_acknowledged`
- `test_lifecycle_retries_retired_index_cleanup_after_cutover`
- `test_lifecycle_rebuild_rejects_a_swap_that_lost_its_source`
- `test_lifecycle_rebuild_preserves_builder_after_failed_creation`
- `test_lifecycle_rebuild_restores_configured_refresh_interval`
- `analyzer_remove_html_char_filters`
- `update_char_filter`
- `default_char_filter`
- `default_tokenizer_configurable`
- `default_tokenizer`
- `update_index_one_way_synonyms`
- `update_index_stemming`
- `update_index_synonyms`
- `update_index_stopwords`
- `serverless_update_omits_replicas_and_uses_5s_refresh_interval`
- `serverless_finish_omits_replicas_and_uses_5s_refresh_interval`
- `index_update_task_pack_unpack_and_timeout_paths_after_elasticsearch_hit`
- `test_rebuild_refuses_a_name_taken_by_an_index_a_write_created`
- `rebuild_applies_properties_to_new_index`

### IndexAddressedTest

- `test_restored_default_pipeline_can_be_reconfigured`
- `test_make_preserves_a_replacement_default_analyzer`
- `test_index_restore_resolves_an_explicit_analyzer_named_standard_or_simple`
- `test_analyzer_named_for_the_largest_integer_keeps_the_default`
- `test_unprefixed_setting_overrides_the_engine_default`
- `test_language_selection_preserves_the_index_definition`
- `test_made_index_owns_its_mapping_properties`
- `test_nested_field_analyzers_are_exposed_by_the_mapping`
- `test_scalar_embeddings_mapping_survives_a_round_trip`
- `test_finished_update_rejects_a_subsequent_alias_target`
- `test_cutover_refuses_an_unexpected_alias_target`
- `test_alias_cutover_accepts_the_same_filter_with_different_json_key_order`
- `test_sync_update_detects_a_later_alias_cutover`
- `test_language_builder_accepts_an_alias_after_language_selection`
- `test_audit_config_honors_explicit_shard_and_replica_counts`
- `test_audit_config_can_override_the_engine_default`
- `test_audit_settings_read_flat_settings_from_elasticsearch`
- `test_settings_restore_their_own_raw_payload`
- `test_audit_index_template_keeps_the_payload_it_was_read_from`
- `test_audit_list_indices_reads_dataset_size_from_the_cat_api`
- `test_audit_index_template_save_accepts_filtered_pattern_lists`
- `test_audit_index_template_save_rejects_missing_acknowledgement`
- `test_audit_index_decodes_the_settings_envelope_from_the_get_api`
- `test_switching_index_connections_uses_the_new_engines_settings`
- `making_another_index_does_not_change_the_first_indexes_analysis`
- `a_field_analyzer_keeps_only_its_own_filters`
- `a_dotted_field_path_keeps_its_own_analyzer`
- `a_subfield_analyzer_keeps_its_parent_path`
- `search_synonyms_follow_lowercase_and_folding`
- `settings_from_raw_keeps_the_pipeline_and_config`
- `aliased_index_get_returns_a_leaf_and_a_missing_path`
- `start_rebuild_restores_the_configured_replicas`
- `language_keeps_the_serverless_flag`
- `listed_index_dataset_size_is_the_dataset_column`
- `a_listed_index_without_a_dataset_column_uses_the_primary_store`
- `a_serverless_update_accepts_null_replicas`
- `an_index_template_reads_its_patterns_from_raw`
- `finish_deletes_only_the_previous_index`
- `a_slower_rebuild_leaves_its_index_behind`
- `a_null_replica_count_is_omitted_from_the_settings`
- `a_physical_index_named_01_is_not_the_alias_1`
- `an_aliased_index_from_raw_keeps_the_alias`
- `a_mapping_field_named_zero_is_read_from_the_index`
- `a_numeric_name_stays_on_the_mapping_and_the_settings`
- `test_literal_dotted_alias_in_index_metadata`
- `test_physical_index_names_follow_utc_through_the_fall_dst_transition`
- `test_pending_rebuild_uses_creation_time_when_legacy_names_sort_in_reverse`
- `test_unpacking_an_update_requires_its_task_id`
- `test_unsuccessful_completed_task_restores_source_writes`
- `test_finish_rejects_an_update_that_is_still_running`
- `test_null_shard_settings_keep_the_configured_counts`
- `test_shard_count_rejects_fractional_values`
- `test_language_selection_uses_its_configured_tokenizer`
- `test_configuring_a_builtin_default_analyzer_pipeline_fails`
- `test_create_if_not_exists_propagates_permission_errors`
- `test_create_if_not_exists_reports_a_conflicting_physical_index`
- `test_search_synonyms_reject_a_builtin_default_analyzer`
- `test_rebuild_finish_never_deletes_the_destination_from_a_retirement_list`
- `test_rebuild_does_not_delete_a_source_if_retirement_cannot_be_confirmed`
- `test_failed_update_propagates_an_error_releasing_its_destination_lock`
- `test_rebuild_rejects_an_unexpected_alias_lookup_status`
- `test_finishing_an_update_refuses_to_replace_an_occupied_new_alias`
- `test_rebuild_rejects_source_indices_with_different_alias_filters`
- `test_abort_keeps_the_index_if_its_alias_update_is_unacknowledged`
- `test_aliased_index_requires_an_alias_in_the_payload`
- `test_disabling_writes_requires_acknowledgement_by_all_shards`
- `test_abort_succeeds_when_the_rebuild_index_is_already_missing`
- `test_abort_reports_an_unexpected_marker_lookup_status`
- `test_index_settings_reject_scalar_analysis`
- `test_analysis_rejects_a_conflicting_token_filter_definition`
- `test_analysis_rejects_a_conflicting_char_filter_definition`
- `test_mapping_ignores_combo_metadata_for_a_missing_parent`

### SigmieIndexTest

- `test_merge_uses_the_index_write_collection`
- `properties_are_automatically_passed_to_searches`
- `name_method_returns_index_name`
- `properties_method_returns_blueprint`
- `to_documents_converts_arrays_to_documents`
- `collect_uses_properties_automatically`
- `custom_index_builder_configuration`

### IndexActionsTest

All cases have a named Rust assertion.
