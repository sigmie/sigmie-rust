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
- `test_rebuild_resumes_aliases_that_need_a_different_physical_name`
- `test_empty_search_synonyms_clear_the_rules_on_a_synonym_field`
- `test_update_combines_raw_normalizers_with_the_requested_default_analyzer`
- `test_a_retried_finish_never_promotes_the_index_of_a_crashed_rebuild`
- `test_lifecycle_failed_async_result_keeps_source_live_and_writable`
- `test_lifecycle_retries_retired_index_cleanup_after_cutover`
- `analyzer_remove_html_char_filters`
- `update_char_filter`
- `default_char_filter`
- `default_tokenizer_configurable`
- `default_tokenizer`
- `update_index_one_way_synonyms`
- `update_index_stemming`
- `update_index_synonyms`
- `update_index_stopwords`
- `index_update_task_pack_unpack_and_timeout_paths_after_elasticsearch_hit`
- `rebuild_applies_properties_to_new_index`

### IndexAddressedTest

- `test_make_preserves_a_replacement_default_analyzer`
- `test_index_restore_resolves_an_explicit_analyzer_named_standard_or_simple`
- `test_analyzer_named_for_the_largest_integer_keeps_the_default`
- `test_unprefixed_setting_overrides_the_engine_default`
- `test_language_selection_preserves_the_index_definition`
- `test_made_index_owns_its_mapping_properties`
- `test_nested_field_analyzers_are_exposed_by_the_mapping`
- `test_scalar_embeddings_mapping_survives_a_round_trip`
- `test_sync_update_detects_a_later_alias_cutover`
- `test_language_builder_accepts_an_alias_after_language_selection`
- `test_settings_restore_their_own_raw_payload`
- `test_switching_index_connections_uses_the_new_engines_settings`
- `making_another_index_does_not_change_the_first_indexes_analysis`
- `a_field_analyzer_keeps_only_its_own_filters`
- `a_dotted_field_path_keeps_its_own_analyzer`
- `a_subfield_analyzer_keeps_its_parent_path`
- `search_synonyms_follow_lowercase_and_folding`
- `settings_from_raw_keeps_the_pipeline_and_config`
- `start_rebuild_restores_the_configured_replicas`
- `language_keeps_the_serverless_flag`
- `finish_deletes_only_the_previous_index`
- `a_slower_rebuild_leaves_its_index_behind`
- `a_physical_index_named_01_is_not_the_alias_1`
- `an_aliased_index_from_raw_keeps_the_alias`
- `test_language_selection_uses_its_configured_tokenizer`
- `test_configuring_a_builtin_default_analyzer_pipeline_fails`
- `test_search_synonyms_reject_a_builtin_default_analyzer`
- `test_rebuild_finish_never_deletes_the_destination_from_a_retirement_list`
- `test_aliased_index_requires_an_alias_in_the_payload`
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
