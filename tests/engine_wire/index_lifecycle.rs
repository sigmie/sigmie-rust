use std::time::Duration;

use serde_json::{Value, json};
use sigmie::engine::{AliasAction, Client, Engine, Error};

use crate::loopback::{Request, fixture, serve_requests};

#[tokio::test]
async fn named_index_validates_every_alias_target_before_deletion() {
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, ""),
            (
                200,
                r#"{"a":{"aliases":{"catalog":{}}},"b":{"aliases":{"catalog":{}}}}"#,
            ),
            (
                404,
                r#"{"error":{"type":"index_not_found_exception","reason":"a was deleted"}}"#,
            ),
            (200, r#"{"acknowledged":true}"#),
            (
                200,
                r#"{"a":{"aliases":{"catalog":{}}},"z":{"aliases":{"unrelated":{}}}}"#,
            ),
        ],
    );
    let index = sigmie::SigmieIndex::new(client, "catalog", sigmie::search::Properties::default()).unwrap();
    assert!(index.exists().await.unwrap());
    index.delete().await.unwrap();
    assert!(matches!(index.delete().await, Err(Error::InvalidResponse(_))));
    let requests = server.join().unwrap();
    assert_eq!(
        requests.iter().map(|r| r.line.as_str()).collect::<Vec<_>>(),
        [
            "HEAD /catalog HTTP/1.1",
            "GET /catalog HTTP/1.1",
            "DELETE /a HTTP/1.1",
            "DELETE /b HTTP/1.1",
            "GET /catalog HTTP/1.1",
        ]
    );
}

#[tokio::test]
async fn test_index_head_distinguishes_a_cluster_error_from_a_missing_index() {
    // HttpAddressedTest::test_audit_index_head_distinguishes_a_cluster_error_from_a_missing_index
    let (client, server) = fixture(Engine::Elasticsearch, &[(404, ""), (503, "")]);
    assert!(!client.index_exists("missing").await.unwrap());
    let error = client.index_exists("movies").await.unwrap_err();
    assert_eq!(error.status(), Some(503));
    server.join().unwrap();
}

#[tokio::test]
async fn test_index_creation_reports_active_shard_timeout() {
    // HttpAddressedTest::test_index_creation_reports_active_shard_timeout
    // IndexAddressedTest::test_audit_index_create_rejects_missing_acknowledgement
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"acknowledged":true,"shards_acknowledged":false}"#),
            (200, r#"{"acknowledged":false}"#),
        ],
    );
    for index in ["first", "second"] {
        assert!(matches!(
            client.create_index(index, &json!({}), &json!({})).await,
            Err(Error::Engine(_))
        ));
    }
    server.join().unwrap();
}

#[tokio::test]
async fn test_bulk_alias_action_exposes_the_action_error() {
    // HttpAddressedTest::test_bulk_alias_action_exposes_the_action_error
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{
        "acknowledged":true,"errors":true,"action_results":[
            {"status":404,"error":{"type":"aliases_not_found_exception","reason":"missing"}}
        ]
    }"#,
        )],
    );
    let error = client
        .update_aliases(&[AliasAction::Remove {
            index: "movies".into(),
            alias: "missing".into(),
            must_exist: Some(true),
        }])
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(404));
    assert_eq!(error.kind(), Some("aliases_not_found_exception"));
    let Error::Engine(error) = error else {
        panic!("expected an engine error");
    };
    assert_eq!(error.reason.as_deref(), Some("missing"));
    assert_eq!(
        error
            .request
            .as_ref()
            .and_then(|request| request.get("actions.0.remove.alias")),
        Some(&json!("missing"))
    );
    assert!(
        error
            .response_body
            .as_deref()
            .is_some_and(|body| body.contains("action_results"))
    );
    assert_eq!(
        server.join().unwrap()[0].json(),
        json!({
            "actions": [{ "remove": { "index": "movies", "alias": "missing", "must_exist": true }}]
        })
    );
}

#[tokio::test]
async fn test_sync_reindex_reports_a_timed_out_copy() {
    // HttpAddressedTest::test_sync_reindex_reports_a_timed_out_copy
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(200, r#"{"timed_out":true,"created":10,"failures":[]}"#)],
    );
    assert!(matches!(
        client.copy_documents("source", "destination", true, None, 0).await,
        Err(Error::InvalidInput(_))
    ));
    let result = client
        .copy_documents("source", "destination", true, Some("normalize"), 20)
        .await;
    let Err(Error::Engine(error)) = result else {
        panic!("expected a timed-out reindex");
    };
    assert_eq!(error.payload["timed_out"], true);
    let requests = server.join().unwrap();
    assert_eq!(
        requests[0].line,
        "POST /_reindex?wait_for_completion=true&refresh=true HTTP/1.1"
    );
    assert_eq!(
        requests[0].json(),
        json!({
            "source": {"index": "source", "size": 20},
            "dest": {"index": "destination", "version_type": "external", "pipeline": "normalize"},
        })
    );
}

#[tokio::test]
async fn test_a_rollover_with_unmet_conditions_returns_its_status() {
    // HttpAddressedTest::test_a_rollover_with_unmet_conditions_returns_its_status
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(
            200,
            r#"{"acknowledged":false,"rolled_over":false,"old_index":"rollover-000001","new_index":"rollover-000002"}"#,
        )],
    );
    let result = client
        .rollover("rollover", &json!({ "conditions": { "max_docs": 1000 } }))
        .await
        .unwrap();
    assert_eq!(result["rolled_over"], false);
    assert_eq!(result["new_index"], "rollover-000002");
    assert_eq!(server.join().unwrap()[0].line, "POST /rollover/_rollover HTTP/1.1");
}

fn packed_update() -> Value {
    json!({
        "source": "source",
        "dest": "dest",
        "old_alias": "movies",
        "new_alias": "movies",
        "requested_replicas": 0,
        "task": "node:1",
        "owns_update_lock": true
    })
}

fn completed_update(response: Value) -> String {
    json!({
        "completed":true,
        "task":{"action":"indices:data/write/reindex","description":"reindex from [source] to [dest]"},
        "response":response,
    })
    .to_string()
}

#[tokio::test]
async fn lifecycle_retirement_retry_preserves_recreated_index() {
    // IndexAddressedTest::test_retry_after_lost_delete_response_preserves_recreated_source
    // IndexUpdateTest::test_lifecycle_wait_can_be_retried_after_the_task_result_expires
    // IndexUpdateTest::test_lifecycle_finish_resumes_cleanup_after_promotion
    let retired = ".sigmie-retired-1d5e6a1edddf2cb59b7bbc0218e03c305de6c11485a2aa0d3bafc7466b4b8e3c";
    let marked = json!({"source":{"aliases":{retired:{"is_hidden":true}}}}).to_string();
    let live = r#"{"dest":{"aliases":{"movies":{}},"mappings":{},"settings":{}}}"#;
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, live),
            (200, &marked),
            (429, r#"{"error":{"type":"process_cluster_event_timeout_exception"}}"#),
            (200, live),
            (200, r#"{"source":{"aliases":{"replacement":{}}}}"#),
            (200, live),
        ],
    );
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed_update()).unwrap();
    assert_eq!(task.finish().await.err().unwrap().status(), Some(429));
    let live = task.wait_and_finish(0).await.unwrap();
    assert_eq!(live.metadata().name, "dest");
    let requests = server.join().unwrap();
    assert_eq!(
        requests.iter().map(|request| request.line.as_str()).collect::<Vec<_>>(),
        [
            "GET /_alias/movies HTTP/1.1",
            "GET /source?ignore_unavailable=true HTTP/1.1",
            "DELETE /source HTTP/1.1",
            "GET /_alias/movies HTTP/1.1",
            "GET /source?ignore_unavailable=true HTTP/1.1",
            "GET /movies HTTP/1.1",
        ],
    );
}

#[tokio::test]
async fn lifecycle_terminal_task_failure_reports_unblock_failure() {
    // IndexUpdateTest::test_lifecycle_update_preserves_the_reindex_error_when_unblocking_also_fails
    let owner = ".sigmie-update-source-1d5e6a1edddf2cb59b7bbc0218e03c305de6c11485a2aa0d3bafc7466b4b8e3c";
    let source = json!({"source":{"aliases":{owner:{"is_hidden":true}}}}).to_string();
    let failed = completed_update(
        json!({"failures":[{"status":400,"cause":{"type":"mapper_parsing_exception"}}],"timed_out":false}),
    );
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, &failed),
            (200, &source),
            (403, r#"{"error":{"type":"security_exception"}}"#),
        ],
    );
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed_update()).unwrap();
    let error = task.is_completed().await.unwrap_err();
    match error {
        Error::LifecycleRecovery { cause, recovery } => {
            assert_eq!(cause.kind(), Some("mapper_parsing_exception"));
            assert_eq!(recovery.kind(), Some("security_exception"));
        }
        error => panic!("expected both failures, got {error:?}"),
    }
    let requests = server.join().unwrap();
    assert_eq!(requests[2].line, format!("PUT /{owner}/_settings HTTP/1.1"));
    assert_eq!(requests[2].json(), json!({"index":{"blocks.write":false}}));
}

#[tokio::test]
async fn lifecycle_missing_or_malformed_task_leaves_source_blocked() {
    // IndexUpdateTest::test_lifecycle_missing_task_status_keeps_source_blocked_for_retry
    // IndexAddressedTest::test_task_status_requires_a_boolean_completion_flag
    // IndexAddressedTest::test_wait_and_finish_propagates_a_task_permission_error
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (404, r#"{"error":{"type":"resource_not_found_exception"}}"#),
            (200, r#"{"completed":"false"}"#),
            (404, r#"{"error":"alias [movies] missing"}"#),
            (403, r#"{"error":{"type":"security_exception"}}"#),
        ],
    );
    let task = sigmie::engine::IndexUpdateTask::unpack(client.clone(), &packed_update()).unwrap();
    assert!(matches!(
        sigmie::engine::IndexUpdateTask::unpack(client, &json!({})),
        Err(Error::InvalidInput(_))
    ));
    assert_eq!(task.is_completed().await.unwrap_err().status(), Some(404));
    assert!(matches!(task.is_completed().await, Err(Error::InvalidResponse(_))));
    assert_eq!(task.wait_and_finish(3).await.err().unwrap().status(), Some(403));
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "GET /_tasks/node%3A1 HTTP/1.1");
    assert_eq!(
        requests[3].line,
        "GET /_tasks/node%3A1?wait_for_completion=true&timeout=1s HTTP/1.1"
    );
}

#[tokio::test]
async fn external_update_failure_preserves_a_missing_or_preblocked_source() {
    let failed = completed_update(json!({"failures":[],"timed_out":false,"updated":1}));
    for preblocked in [false, true] {
        let mut responses = vec![(200, failed.as_str())];
        if !preblocked {
            responses.push((404, r#"{"error":{"type":"index_not_found_exception"}}"#));
        }
        let (client, server) = fixture(Engine::Elasticsearch, &responses);
        let mut packed = packed_update();
        packed["owns_update_lock"] = json!(false);
        packed["source_was_write_blocked"] = json!(preblocked);
        let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed).unwrap();
        assert!(matches!(task.is_completed().await, Err(Error::Lifecycle(_))));
        assert!(
            server
                .join()
                .unwrap()
                .iter()
                .all(|request| request.line.starts_with("GET "))
        );
    }
}

#[tokio::test]
async fn foreign_or_unidentified_task_cannot_promote_or_release_an_owned_update() {
    let unrelated = r#"{"completed":true,"task":{"action":"indices:data/write/reindex","description":"reindex from [source] to [other]"},"response":{"failures":[],"timed_out":false}}"#;
    let anonymous = r#"{"completed":true,"response":{"failures":[{"cause":{"type":"mapper_parsing_exception"}}],"timed_out":false}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, unrelated), (200, anonymous)]);
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed_update()).unwrap();
    assert!(matches!(task.is_completed().await, Err(Error::Lifecycle(_))));
    assert_eq!(
        task.is_completed().await.unwrap_err().kind(),
        Some("mapper_parsing_exception")
    );
    assert!(
        server
            .join()
            .unwrap()
            .iter()
            .all(|request| request.line.starts_with("GET /_tasks/"))
    );
}

#[tokio::test]
async fn lifecycle_create_if_absent_resolves_alias_creation_races() {
    // IndexAddressedTest::test_create_if_not_exists_returns_an_alias_created_between_checks
    let definition = sigmie::engine::IndexDefinition::new(&json!({}), &json!({})).unwrap();
    for create_status in [200, 404] {
        let missing = r#"{"error":{"type":"index_not_found_exception"}}"#;
        let existing = r#"{"created-elsewhere":{"aliases":{"movies":{}},"settings":{},"mappings":{}}}"#;
        let mut responses = vec![(404, missing), (create_status, "")];
        if create_status == 404 {
            responses.push((400, r#"{"error":{"type":"illegal_state_exception"}}"#));
        }
        responses.push((200, existing));
        let (client, server) = fixture(Engine::Elasticsearch, &responses);
        let index = client
            .create_managed_index_if_absent("movies", &definition)
            .await
            .unwrap();
        assert_eq!(index.metadata().name, "created-elsewhere");
        assert_eq!(server.join().unwrap().len(), responses.len());
    }
}

#[tokio::test]
async fn lifecycle_serverless_rebuild_uses_nested_refresh_without_shard_counts() {
    // IndexAddressedTest::test_audit_serverless_rebuild_does_not_restore_replicas
    // IndexAddressedTest::test_audit_rebuild_uses_nested_refresh_configuration
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(404, "{}"), (404, ""), (200, "{}"), (200, r#"{"acknowledged":true}"#)],
    );
    let definition = sigmie::engine::IndexDefinition::new(
        &json!({"index":{"number_of_replicas":"2","number_of_shards":1,"refresh_interval":"4s"}}),
        &json!({}),
    )
    .unwrap();
    let rebuild = client
        .with_serverless()
        .start_rebuild("movies", &definition)
        .await
        .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[3].line, format!("PUT /{} HTTP/1.1", rebuild.name()));
    let body = requests[3].json();
    assert_eq!(body["settings"], json!({"refresh_interval":"-1"}));
    assert_eq!(body["mappings"]["_meta"]["rebuild_refresh"], "4s");
    assert!(body["mappings"]["_meta"]["rebuild_replicas"].is_null());
}

#[tokio::test]
async fn lifecycle_wait_retries_real_engine_timeout_statuses_and_promotes_on_last_poll() {
    // IndexUpdateTest::test_wait_and_finish_allows_time_between_pending_polls
    // IndexUpdateTest::test_lifecycle_wait_promotes_on_the_last_poll_without_rereading_the_task
    // IndexUpdateTest::test_lifecycle_update_swaps_the_alias_atomically
    const DEST_HASH: &str = "1d5e6a1edddf2cb59b7bbc0218e03c305de6c11485a2aa0d3bafc7466b4b8e3c";
    let owner = format!(".sigmie-update-source-{DEST_HASH}");
    let retired = format!(".sigmie-retired-{DEST_HASH}");
    // IndexUpdateTest::test_lifecycle_filtered_alias_keeps_an_unsigned_long_term
    let old = r#"{"source":{"aliases":{"movies":{"filter":{"term":{"serial":18446744073709551615}}}}}}"#;
    let locked = json!({"source":{"aliases":{"movies":{},owner.clone():{"is_hidden":true}}}}).to_string();
    let retired = json!({"source":{"aliases":{retired:{"is_hidden":true}}}}).to_string();
    let live = r#"{"dest":{"aliases":{"movies":{}},"mappings":{},"settings":{}}}"#;
    let ack = r#"{"acknowledged":true}"#;
    let completed = completed_update(json!({"failures":[],"timed_out":false,"updated":0}));
    let elasticsearch_7 = completed.replace("to [dest]", "to [dest][_doc]");
    for (engine, timeout, completed) in [
        (Engine::Elasticsearch, 429, elasticsearch_7.as_str()),
        (Engine::OpenSearch, 500, completed.as_str()),
    ] {
        let (client, server) = fixture(
            engine,
            &[
                (200, old),
                (timeout, r#"{"error":{"type":"timeout_exception"}}"#),
                (200, completed),
                (200, old),
                (200, ack),
                (200, old),
                (200, &locked),
                (200, ack),
                (200, &retired),
                (200, ack),
                (200, live),
            ],
        );
        let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed_update()).unwrap();
        assert_eq!(task.wait_and_finish(2).await.unwrap().metadata().name, "dest");
        let requests = server.join().unwrap();
        let task_requests = requests
            .iter()
            .filter(|request| request.line.starts_with("GET /_tasks"))
            .collect::<Vec<_>>();
        assert_eq!(task_requests.len(), 2);
        assert!(
            task_requests
                .iter()
                .all(|request| request.line.contains("wait_for_completion=true&timeout=1s"))
        );
        let actions = requests
            .iter()
            .filter(|request| request.line == "POST /_aliases HTTP/1.1")
            .map(Request::json)
            .collect::<Vec<_>>();
        assert_eq!(actions.len(), 1);
        assert_eq!(
            actions[0]["actions"][0]["remove"],
            json!({"index":"source","alias":"movies","must_exist":true})
        );
        assert_eq!(actions[0]["actions"][1]["remove"]["alias"], owner);
        assert_eq!(
            actions[0]["actions"][3]["add"],
            json!({
                "index":"dest","alias":"movies","is_write_index":true,
                "filter":{"term":{"serial":u64::MAX}},
            })
        );
    }
}

#[tokio::test]
async fn lifecycle_settings_must_be_acknowledged_before_cutover() {
    // IndexAddressedTest::test_update_does_not_promote_an_index_when_settings_are_unacknowledged
    let old = r#"{"source":{"aliases":{"movies":{}}}}"#;
    let completed = completed_update(json!({"failures":[],"timed_out":false}));
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(200, old), (200, &completed), (200, old), (200, "{}")],
    );
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed_update()).unwrap();
    assert!(matches!(task.finish().await, Err(Error::Engine(_))));
    assert_eq!(server.join().unwrap()[3].line, "PUT /dest/_settings HTTP/1.1");
}

#[test]
fn lifecycle_index_definition_matches_normalized_settings_and_mapping() {
    // IndexAddressedTest::test_human_readable_creation_date_is_not_replayed_as_an_index_setting
    // IndexAddressedTest::test_audit_index_config_keeps_a_fractional_merge_setting
    // IndexAddressedTest::test_audit_settings_config_keeps_list_values
    // IndexAddressedTest::test_settings_restore_mixed_prefixed_and_unprefixed_keys
    // IndexAddressedTest::test_audit_mapping_round_trip_keeps_dynamic_rules
    use sigmie::engine::IndexDefinition;

    let mappings = json!({
        "dynamic_templates": [{"strings":{"match_mapping_type":"string","mapping":{"type":"keyword"}}}],
        "properties": {"0":{"type":"long"}},
    });
    let definition = IndexDefinition::new(
        &json!({
            "index.number_of_replicas":4,
            "number_of_replicas":0,
            "index.creation_date_string":"2026-01-01",
            "index.version.created":"9010399",
            "index.merge.policy.deletes_pct_allowed":21.5,
            "index.routing.allocation.include._tier_preference":["data_hot","data_content"],
        }),
        &mappings,
    )
    .unwrap();
    assert_eq!(definition.settings()["number_of_replicas"], 0);
    assert!(!definition.settings().contains_key("creation_date_string"));
    assert!(!definition.settings().contains_key("version.created"));
    let actual = json!({
        "settings":{
            "index.number_of_replicas":"0",
            "index.merge.policy.deletes_pct_allowed":"21.5",
            "index.routing.allocation.include._tier_preference":["data_hot","data_content"],
            "index.uuid":"engine-owned",
        },
        "mappings":mappings,
    });
    assert!(definition.matches(&actual));
    let mut changed = actual;
    changed["mappings"]["dynamic_templates"][0]["strings"]["mapping"]["type"] = json!("text");
    assert!(!definition.matches(&changed));
    assert!(IndexDefinition::new(&json!({"index.number_of_shards":2.5}), &mappings).is_err());
    assert!(IndexDefinition::new(&json!({"index.analysis":"invalid"}), &mappings).is_err());
}

#[tokio::test]
async fn lifecycle_resolves_one_index_by_its_physical_response_key() {
    // IndexActionsTest::get_index_uses_response_key_as_name_when_provided_name_is_absent
    // IndexAddressedTest::get_index_uses_the_physical_name_for_a_date_math_index
    // IndexAddressedTest::a_numeric_index_name_stays_a_string
    // IndexAddressedTest::test_audit_index_from_raw_keeps_the_inspectable_payload
    let response = r#"{"123":{"aliases":{"movies.current":{}},"settings":{"index":{"number_of_replicas":"0"}},"mappings":{"properties":{"0":{"type":"long"}}}}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, response), (200, response)]);
    let index = client.resolve_index("<movies-{now/d}>").await.unwrap().unwrap();
    assert_eq!(index.name, "123");
    assert_eq!(index.raw["mappings"]["properties"]["0"]["type"], "long");
    let managed = client.managed_index("movies.current").await.unwrap().unwrap();
    assert_eq!(managed.alias(), "movies.current");
    assert_eq!(managed.metadata().raw, index.raw);
    let requests = server.join().unwrap();
    assert!(requests[0].line.contains("now%2Fd"));
    assert_eq!(requests[1].line, "GET /movies.current HTTP/1.1");
}

#[tokio::test]
async fn lifecycle_alias_creation_requires_acknowledgement() {
    // IndexAddressedTest::test_audit_alias_creation_rejects_missing_acknowledgement
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, "{}")]);
    assert!(matches!(
        client.create_alias("source", "movies").await,
        Err(Error::Engine(_))
    ));
    assert_eq!(server.join().unwrap()[0].line, "PUT /source/_alias/movies HTTP/1.1");
}

#[tokio::test]
async fn lifecycle_bulk_creation_keeps_required_replicas() {
    // IndexAddressedTest::test_bulk_index_creation_respects_required_active_shard_copies
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(404, "{}"), (404, ""), (200, "{}"), (200, r#"{"acknowledged":true}"#)],
    );
    let definition = sigmie::engine::IndexDefinition::new(
        &json!({"index":{"number_of_replicas":2,"write":{"wait_for_active_shards":"2"}}}),
        &json!({}),
    )
    .unwrap();
    client.start_rebuild("movies", &definition).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[3].json()["settings"]["number_of_replicas"], 2);
}

#[tokio::test]
async fn lifecycle_async_copy_requires_a_task_id() {
    // IndexAddressedTest::test_starting_an_update_requires_a_reindex_task_id
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, "{}")]);
    let body = json!({"source":{"index":"source"},"dest":{"index":"dest"}});
    assert!(matches!(
        client.reindex(&body, false).await,
        Err(Error::InvalidResponse(_))
    ));
    assert_eq!(
        server.join().unwrap()[0].line,
        "POST /_reindex?wait_for_completion=false HTTP/1.1"
    );
}

#[tokio::test]
async fn rebuild_resume_orders_creation_dates_and_abort_checks_acknowledgement() {
    // IndexAddressedTest::test_pending_rebuild_uses_creation_time_when_legacy_names_sort_in_reverse
    // IndexAddressedTest::test_abort_keeps_the_index_if_its_alias_update_is_unacknowledged
    // IndexAddressedTest::test_abort_succeeds_when_the_rebuild_index_is_already_missing
    let row = |name: &str, created: &str| {
        let hash = ring::digest::digest(&ring::digest::SHA256, name.as_bytes());
        let hash = hash
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let pending = format!(".sigmie-rebuild-pending-{hash}");
        json!({
            "aliases":{pending:{"is_hidden":true}},
            "mappings":{"_meta":{"rebuild_of":"movies"}},
            "settings":{"index":{"creation_date":created}},
        })
    };
    let earlier = "movies_20241103015959000000";
    let later = "movies_20241103010000000000";
    let pending = json!({earlier:row(earlier,"1730613599000"),later:row(later,"1730613600000")}).to_string();
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, &pending),
            (200, r#"{"acknowledged":false}"#),
            (404, r#"{"error":{"type":"index_not_found_exception"}}"#),
        ],
    );
    let rebuild = client.rebuilding("movies").await.unwrap().unwrap();
    assert_eq!(rebuild.name(), later);
    let debug = format!("{rebuild:?}");
    assert!(debug.contains(later) && !debug.contains(".sigmie-rebuild-pending"));
    assert!(rebuild.abort().await.is_err());
    rebuild.abort().await.unwrap();

    let requests = server.join().unwrap();
    assert_eq!(
        requests[0].line,
        "GET /movies_*?expand_wildcards=open%2Chidden&allow_no_indices=true HTTP/1.1"
    );
    assert_eq!(requests[1].line, "POST /_aliases HTTP/1.1");
    assert_eq!(requests[2].line, requests[1].line);
    assert_eq!(requests[2].json()["actions"][0]["remove"]["index"], later);
}

#[tokio::test]
async fn write_blocks_and_deletes_require_engine_acknowledgements() {
    // IndexAddressedTest::test_disabling_writes_requires_acknowledgement_by_all_shards
    // HttpAddressedTest::test_delete_reports_unacknowledged_deletion
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (
                200,
                r#"{"acknowledged":true,"shards_acknowledged":false,"indices":[{"name":"source","blocked":true}]}"#,
            ),
            (200, r#"{"acknowledged":false,"shards_acknowledged":true}"#),
            (200, r#"{"acknowledged":true,"shards_acknowledged":true}"#),
            (200, r#"{"acknowledged":true}"#),
            (200, r#"{"acknowledged":false}"#),
        ],
    );
    assert!(client.block_writes("source").await.is_err());
    assert!(client.block_writes("source").await.is_err());
    client.block_writes("source").await.unwrap();
    client.unblock_writes("source").await.unwrap();
    assert!(client.delete_index("source").await.is_err());

    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "PUT /source/_block/write HTTP/1.1");
    assert_eq!(requests[3].line, "PUT /source/_settings HTTP/1.1");
    assert_eq!(requests[3].json(), json!({"index":{"blocks.write":false}}));
    assert_eq!(requests[4].line, "DELETE /source HTTP/1.1");
}

#[tokio::test]
async fn create_if_absent_rejects_an_occupied_physical_name_and_propagates_permissions() {
    // IndexAddressedTest::test_create_if_not_exists_propagates_permission_errors
    // IndexAddressedTest::test_create_if_not_exists_reports_a_conflicting_physical_index
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (403, r#"{"error":{"type":"security_exception"}}"#),
            (200, r#"{"01":{"aliases":{},"mappings":{},"settings":{}}}"#),
        ],
    );
    let definition = sigmie::engine::IndexDefinition::new(&json!({}), &json!({})).unwrap();
    assert_eq!(
        client
            .create_managed_index_if_absent("movies", &definition)
            .await
            .err()
            .unwrap()
            .status(),
        Some(403)
    );
    assert!(
        client
            .create_managed_index_if_absent("01", &definition)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("physical index")
    );
    let requests = server.join().unwrap();
    assert_eq!(requests[0].line, "GET /movies HTTP/1.1");
    assert_eq!(requests[1].line, "GET /01 HTTP/1.1");
}

#[tokio::test]
async fn physical_index_deletion_deduplicates_an_alias_and_its_target() {
    // HttpAddressedTest::test_deleting_an_alias_and_its_physical_index_deletes_once
    let row = r#"{"movies_2026":{"aliases":{"movies":{}},"mappings":{},"settings":{}}}"#;
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(200, row), (200, row), (200, r#"{"acknowledged":true}"#)],
    );
    client.delete_indices(&["movies", "movies_2026"]).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(
        requests.iter().map(|request| request.line.as_str()).collect::<Vec<_>>(),
        [
            "GET /movies HTTP/1.1",
            "GET /movies_2026 HTTP/1.1",
            "DELETE /movies_2026 HTTP/1.1"
        ]
    );
}

fn marker(prefix: &str, name: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, name.as_bytes());
    let hash = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!(".sigmie-{prefix}-{hash}")
}

fn pending_rebuild(targets: &[&str]) -> String {
    let name = "movies_20241103015959000000";
    json!({name:{
        "aliases":{(marker("rebuild-pending",name)):{"is_hidden":true}},
        "mappings":{"_meta":{"rebuild_of":"movies","rebuild_targets":targets,"rebuild_replicas":0,"rebuild_refresh":"30s"}},
        "settings":{"index":{"creation_date":"1730613599000"}},
    }}).to_string()
}

#[tokio::test]
async fn incomplete_or_failed_tasks_keep_the_source_alias_and_restore_writes_when_terminal() {
    // IndexAddressedTest::test_unpacking_an_update_requires_its_task_id
    // IndexAddressedTest::test_finish_rejects_an_update_that_is_still_running
    // IndexAddressedTest::test_unsuccessful_completed_task_restores_source_writes
    // IndexUpdateTest::test_task_polling_surfaces_async_reindex_failures_and_restores_writes
    // IndexUpdateTest::test_lifecycle_failed_async_result_keeps_source_live_and_writable
    let old = r#"{"source":{"aliases":{"movies":{}}}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, old), (200, r#"{"completed":false}"#)]);
    let mut missing_task = packed_update();
    missing_task.as_object_mut().unwrap().remove("task");
    assert!(matches!(
        sigmie::engine::IndexUpdateTask::unpack(client.clone(), &missing_task),
        Err(Error::InvalidInput(_))
    ));
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed_update()).unwrap();
    assert!(task.finish().await.err().unwrap().to_string().contains("still running"));
    assert_eq!(server.join().unwrap().len(), 2);

    let owner = marker("update-source", "dest");
    let marked = json!({"source":{"aliases":{owner.clone():{"is_hidden":true}}}}).to_string();
    for result in [
        json!({"failures":[{"cause":{"type":"mapper_parsing_exception"}}]}),
        json!({"failures":[],"canceled":"by user request"}),
        json!({"failures":[],"updated":1}),
    ] {
        let reply = completed_update(result);
        let (client, server) = fixture(
            Engine::Elasticsearch,
            &[
                (200, old),
                (200, &reply),
                (200, &marked),
                (200, r#"{"acknowledged":true}"#),
                (200, r#"{"acknowledged":true}"#),
                (200, old),
            ],
        );
        let task = sigmie::engine::IndexUpdateTask::unpack(client.clone(), &packed_update()).unwrap();
        assert!(task.finish().await.is_err());
        assert_eq!(client.resolve_index("movies").await.unwrap().unwrap().name, "source");
        let requests = server.join().unwrap();
        assert_eq!(requests[3].line, format!("PUT /{owner}/_settings HTTP/1.1"));
        assert_eq!(requests[3].json(), json!({"index":{"blocks.write":false}}));
        assert!(
            requests[4].json()["actions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|action| action["remove"].is_object())
        );
        assert!(!requests.iter().any(|request| request.line.starts_with("DELETE ")));
    }
}

#[tokio::test]
async fn pending_rebuild_rejects_changed_sources_or_incompatible_filters() {
    // IndexAddressedTest::test_cutover_refuses_an_unexpected_alias_target
    // IndexAddressedTest::test_rebuild_rejects_source_indices_with_different_alias_filters
    // IndexUpdateTest::test_lifecycle_rebuild_rejects_a_swap_that_lost_its_source
    let pending = pending_rebuild(&["one", "two"]);
    let sources = r#"{"one":{"aliases":{"movies":{}}},"two":{"aliases":{"movies":{}}}}"#;
    for (response, expected, extra) in [
        (r#"{"one":{"aliases":{"movies":{}}}}"#, "changed before cutover", false),
        (
            r#"{"one":{"aliases":{"movies":{}}},"two":{"aliases":{"movies":{}}},"additional":{"aliases":{"movies":{}}}}"#,
            "changed before cutover",
            false,
        ),
        (
            r#"{"one":{"aliases":{"movies":{"filter":{"term":{"year":1999}}}}},"two":{"aliases":{"movies":{"filter":{"term":{"year":2003}}}}}}"#,
            "different alias filters",
            true,
        ),
    ] {
        let mut replies = vec![(200, pending.as_str()), (200, response), (200, response)];
        if extra {
            replies.push((200, sources));
        }
        let (client, server) = fixture(Engine::Elasticsearch, &replies);
        let rebuild = client.rebuilding("movies").await.unwrap().unwrap();
        let error = rebuild.finish(0).await.err().unwrap();
        assert!(error.to_string().contains(expected), "{error}");
        let requests = server.join().unwrap();
        assert!(requests.iter().all(|request| request.line.starts_with("GET ")));
    }
}

#[tokio::test]
async fn rebuild_compares_numeric_targets_as_strings_and_moves_equal_filters_atomically() {
    // IndexAddressedTest::test_alias_cutover_accepts_the_same_filter_with_different_json_key_order
    // IndexUpdateTest::test_lifecycle_rebuild_compares_numeric_index_names_as_strings
    // IndexUpdateTest::test_lifecycle_rebuild_restores_configured_refresh_interval
    const TARGET: &str = "movies_20241103015959000000";
    let pending = pending_rebuild(&["01", "1"]);
    let aliases = r#"{"01":{"aliases":{"movies":{"filter":{"range":{"price":{"gt":10,"lt":50}}}}}},"1":{"aliases":{"movies":{"filter":{"range":{"price":{"lt":50,"gt":10}}}}}}}"#;
    let found = r#"{"01":{"aliases":{"movies":{}}},"1":{"aliases":{"movies":{}}}}"#;
    let retained = marker("retired", TARGET);
    let first = json!({"01":{"aliases":{retained.clone():{}}}}).to_string();
    let second = json!({"1":{"aliases":{retained:{}}}}).to_string();
    let live = json!({TARGET:{"aliases":{"movies":{}},"settings":{"index":{"refresh_interval":"30s"}},"mappings":{}}})
        .to_string();
    let ack = r#"{"acknowledged":true}"#;
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, &pending),
            (200, aliases),
            (200, aliases),
            (200, found),
            (200, "{}"),
            (200, r#"{"count":0}"#),
            (200, ack),
            (200, aliases),
            (200, found),
            (200, ack),
            (200, &first),
            (200, ack),
            (200, &second),
            (200, ack),
            (200, &live),
        ],
    );
    let rebuild = client.rebuilding("movies").await.unwrap().unwrap();
    let index = rebuild.finish(0).await.unwrap();
    assert_eq!(index.metadata().name, TARGET);
    let requests = server.join().unwrap();
    assert_eq!(requests[6].json()["refresh_interval"], "30s");
    let actions = requests[9].json();
    assert_eq!(actions["actions"][0]["remove"]["index"], "01");
    assert_eq!(actions["actions"][1]["remove"]["index"], "1");
    assert_eq!(
        actions["actions"][3]["add"]["filter"],
        json!({"range":{"price":{"gt":10,"lt":50}}})
    );
    assert_eq!(requests[11].line, "DELETE /01 HTTP/1.1");
    assert_eq!(requests[13].line, "DELETE /1 HTTP/1.1");
}

#[tokio::test]
async fn rebuild_abort_retries_its_owned_index_and_keeps_fill_failures() {
    // IndexUpdateTest::test_lifecycle_abort_can_retry_a_failed_delete
    // IndexUpdateTest::test_lifecycle_rebuild_reports_the_fill_error_if_abort_fails
    // IndexUpdateTest::test_lifecycle_rebuild_preserves_builder_after_failed_creation
    let name = "movies_20241103015959000000";
    let pending = pending_rebuild(&[]);
    let marked = json!({name:{"aliases":{(marker("rebuild-aborted",name)):{"is_hidden":true}}}}).to_string();
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, &pending),
            (200, r#"{"acknowledged":true}"#),
            (200, &marked),
            (200, r#"{"acknowledged":false}"#),
            (404, r#"{"error":{"type":"aliases_not_found_exception"}}"#),
            (200, &marked),
            (200, r#"{"acknowledged":true}"#),
        ],
    );
    let rebuild = client.rebuilding("movies").await.unwrap().unwrap();
    assert!(rebuild.abort().await.is_err());
    rebuild.abort().await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[3].line, format!("DELETE /{name} HTTP/1.1"));
    assert_eq!(requests[6].line, requests[3].line);

    let definition =
        sigmie::engine::IndexDefinition::new(&json!({"number_of_replicas":1,"refresh_interval":"30s"}), &json!({}))
            .unwrap();
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (404, "{}"),
            (404, ""),
            (200, "{}"),
            (403, r#"{"error":{"type":"security_exception"}}"#),
        ],
    );
    assert_eq!(
        client
            .start_rebuild("movies", &definition)
            .await
            .err()
            .unwrap()
            .status(),
        Some(403)
    );
    assert_eq!(definition.settings()["number_of_replicas"], 1);
    assert_eq!(definition.settings()["refresh_interval"], "30s");
    assert_eq!(server.join().unwrap().len(), 4);

    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (404, "{}"),
            (404, ""),
            (200, "{}"),
            (200, r#"{"acknowledged":true}"#),
            (403, r#"{"error":{"type":"security_exception"}}"#),
        ],
    );
    let result = client
        .rebuild_index("movies", &definition, 0, |_| async {
            Err::<(), _>(Error::Validation("could not fill the index".into()))
        })
        .await;
    assert!(matches!(result,Err(Error::LifecycleRecovery {cause,recovery})
        if cause.to_string()=="could not fill the index" && recovery.status()==Some(403)));
    assert_eq!(server.join().unwrap().len(), 5);
}

#[tokio::test]
async fn explicit_cleanup_handles_many_long_names_and_a_removed_index() {
    // ApiAssertionsExampleTest::test_cleanup_handles_many_long_index_names
    // ApiAssertionsExampleTest::test_cleanup_tolerates_an_index_removed_after_listing
    let prefix = format!("long-{}", "a".repeat(220));
    let names = (0..24).map(|pos| format!("{prefix}-{pos:02}")).collect::<Vec<_>>();
    let definitions = names
        .iter()
        .map(|name| json!({name:{"aliases":{},"settings":{},"mappings":{}}}).to_string())
        .collect::<Vec<_>>();
    let mut replies = definitions.iter().map(|row| (200, row.as_str())).collect::<Vec<_>>();
    replies.push((404, r#"{"error":{"type":"index_not_found_exception"}}"#));
    replies.extend((1..24).map(|_| (200, r#"{"acknowledged":true}"#)));
    let (client, server) = fixture(Engine::Elasticsearch, &replies);
    let params = names.iter().map(String::as_str).collect::<Vec<_>>();
    client.delete_indices(&params).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 48);
    for (name, request) in names.iter().zip(&requests[24..]) {
        assert_eq!(request.line, format!("DELETE /{name} HTTP/1.1"));
    }
}

#[tokio::test]
async fn resumed_serverless_rebuilds_restore_the_default_interval_without_replicas() {
    // IndexAddressedTest::a_null_replica_count_is_omitted_from_the_settings
    // IndexUpdateTest::serverless_finish_omits_replicas_and_uses_5s_refresh_interval
    const TARGET: &str = "movies_20241103015959000000";
    let mut pending: Value = serde_json::from_str(&pending_rebuild(&[])).unwrap();
    let meta = pending[TARGET]["mappings"]["_meta"].as_object_mut().unwrap();
    meta.insert("rebuild_replicas".into(), Value::Null);
    meta.remove("rebuild_refresh");
    let pending = pending.to_string();
    let live = json!({TARGET:{"aliases":{"movies":{}},"mappings":{},"settings":{"index":{"refresh_interval":"5s"}}}})
        .to_string();
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, &pending),
            (404, "{}"),
            (404, "{}"),
            (200, "{}"),
            (200, r#"{"count":0}"#),
            (200, r#"{"acknowledged":true}"#),
            (404, "{}"),
            (200, r#"{"acknowledged":true}"#),
            (200, &live),
        ],
    );
    let client = client.with_serverless();
    let pending = client.rebuilding("movies").await.unwrap().unwrap();
    let live = pending.finish(0).await.unwrap();
    assert_eq!(
        live.metadata().get("settings.index.refresh_interval"),
        Some(&json!("5s"))
    );
    let requests = server.join().unwrap();
    let settings = requests[5].json();
    assert_eq!(settings["refresh_interval"], "5s");
    assert!(settings.get("number_of_replicas").is_none());
}

#[tokio::test]
async fn failed_refresh_or_async_submission_restores_owned_source_writes() {
    // IndexUpdateTest::test_lifecycle_update_does_not_copy_after_a_failed_source_refresh
    // IndexUpdateTest::test_lifecycle_async_start_failure_restores_writes_after_refreshing
    for fail_refresh in [true, false] {
        let mut destination = String::new();
        let mut owner = String::new();
        let mut blocked = false;
        let mut refreshed = false;
        let (endpoint, server) = serve_requests(if fail_refresh { 12 } else { 13 }, move |request| {
            let raw = request.line.split_whitespace().collect::<Vec<_>>();
            let (method, path) = (raw[0], raw[1].split('?').next().unwrap());
            let mut status = 200;
            let response = match (method, path) {
                ("GET", "/movies") => {
                    let aliases = if owner.is_empty() || !blocked {
                        json!({"movies":{}})
                    } else {
                        json!({"movies":{},owner.clone():{"is_hidden":true}})
                    };
                    json!({"source":{"aliases":aliases,"settings":{"index":{"uuid":"source-uuid"}},"mappings":{}}})
                }
                ("GET", "/source") => {
                    let aliases = if owner.is_empty() {
                        json!({"movies":{}})
                    } else {
                        json!({"movies":{},owner.clone():{"is_hidden":true}})
                    };
                    json!({"source":{"aliases":aliases,"settings":{"index":{"uuid":"source-uuid"}},"mappings":{}}})
                }
                ("PUT", path) if path.starts_with("/movies_") => {
                    destination = path[1..].into();
                    json!({"acknowledged":true,"shards_acknowledged":true})
                }
                ("POST", "/_aliases") if owner.is_empty() => {
                    let actions = request.json();
                    assert_eq!(actions["actions"][0]["add"]["index"], "source");
                    assert_eq!(actions["actions"][1]["add"]["index"], destination);
                    owner = actions["actions"][0]["add"]["alias"].as_str().unwrap().into();
                    json!({"acknowledged":true})
                }
                ("GET", path) if path == format!("/{destination}/_settings") => {
                    json!({destination.clone():{"settings":{}}})
                }
                ("PUT", path) if path == format!("/{owner}/_block/write") => {
                    blocked = true;
                    json!({"acknowledged":true,"shards_acknowledged":true})
                }
                ("POST", "/source/_refresh") => {
                    assert!(blocked);
                    refreshed = !fail_refresh;
                    json!({"_shards":{"failed":u8::from(fail_refresh)}})
                }
                ("POST", "/_reindex") => {
                    assert!(refreshed && blocked, "reindex ran before source refresh");
                    status = 403;
                    json!({"error":{"type":"security_exception"}})
                }
                ("GET", path) if path == format!("/_alias/{owner}") => json!({"source":{"aliases":{owner.clone():{}}}}),
                ("PUT", path) if path == format!("/{owner}/_settings") => {
                    assert_eq!(request.json(), json!({"index":{"blocks.write":false}}));
                    blocked = false;
                    json!({"acknowledged":true})
                }
                ("POST", "/_aliases") => {
                    assert!(!blocked);
                    assert!(
                        request.json()["actions"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .all(|action| action["remove"].is_object())
                    );
                    json!({"acknowledged":true})
                }
                _ => panic!("unexpected wire request: {}", request.line),
            };
            (status, "", response.to_string().into_bytes())
        });
        let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
        let index = client.managed_index("movies").await.unwrap().unwrap();
        let definition = sigmie::engine::IndexDefinition::new(&json!({"number_of_replicas":0}), &json!({})).unwrap();
        let error = index.start_update(&definition).await.err().unwrap();
        assert_eq!(error.status(), Some(if fail_refresh { 200 } else { 403 }));
        assert_eq!(client.resolve_index("movies").await.unwrap().unwrap().name, "source");
        let requests = server.join().unwrap();
        assert_eq!(
            requests
                .iter()
                .any(|request| request.line.starts_with("POST /_reindex")),
            !fail_refresh
        );
    }
}

#[tokio::test]
async fn serverless_update_long_polls_once_and_restores_no_replica_override() {
    // IndexAddressedTest::a_serverless_update_accepts_null_replicas
    // IndexUpdateTest::test_lifecycle_wait_does_not_spend_all_attempts_before_the_task_can_finish
    // IndexUpdateTest::serverless_update_omits_replicas_and_uses_5s_refresh_interval
    let mut packed = packed_update();
    packed["requested_replicas"] = Value::Null;
    let owner = marker("update-source", "dest");
    let retired = marker("retired", "dest");
    let locked = json!({"source":{"aliases":{"movies":{},owner.clone():{"is_hidden":true}}}}).to_string();
    let marked = json!({"source":{"aliases":{retired:{}}}}).to_string();
    let old = r#"{"source":{"aliases":{"movies":{}}}}"#;
    let live = r#"{"dest":{"aliases":{"movies":{}},"mappings":{},"settings":{"index":{"refresh_interval":"5s"}}}}"#;
    let result = completed_update(json!({"failures":[],"timed_out":false,"created":1,"total":1}));
    let responses = [
        (200, old),
        (200, result.as_str()),
        (200, old),
        (200, r#"{"acknowledged":true}"#),
        (200, old),
        (200, locked.as_str()),
        (200, r#"{"acknowledged":true}"#),
        (200, marked.as_str()),
        (200, r#"{"acknowledged":true}"#),
        (200, live),
    ];
    let mut replies = responses
        .into_iter()
        .map(|(status, body)| (status, body.as_bytes().to_vec()))
        .collect::<Vec<_>>()
        .into_iter();
    let (endpoint, server) = serve_requests(10, move |request| {
        if request.line.starts_with("GET /_tasks/") {
            assert!(request.line.contains("wait_for_completion=true&timeout=1s"));
            std::thread::sleep(Duration::from_millis(100));
        }
        let (status, body) = replies.next().unwrap();
        (status, "", body)
    });
    let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap().with_serverless();
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed).unwrap();
    let result = task.wait_and_finish(1).await.unwrap();
    assert_eq!(result.metadata().name, "dest");
    let requests = server.join().unwrap();
    assert_eq!(requests[3].json(), json!({"refresh_interval":"5s"}));
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.line.starts_with("GET /_tasks/"))
            .count(),
        1
    );
}

#[tokio::test]
async fn completing_an_update_checks_alias_ownership_before_cutover() {
    // IndexAddressedTest::test_finishing_an_update_refuses_to_replace_an_occupied_new_alias
    let task_success = completed_update(json!({"failures":[],"timed_out":false,"created":1,"total":1}));
    let reserved = r#"{"occupied":{"aliases":{"next":{}}}}"#;
    let old = r#"{"source":{"aliases":{"movies":{}}}}"#;
    let owner = marker("update-source", "dest");
    let locked = json!({"source":{"aliases":{owner:{}}}}).to_string();
    let mut packed = packed_update();
    packed["new_alias"] = json!("next");
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, reserved),
            (200, &task_success),
            (200, reserved),
            (200, r#"{"acknowledged":true}"#),
            (200, old),
            (200, reserved),
            (200, &locked),
        ],
    );
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed).unwrap();
    assert!(
        task.finish()
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("already in use")
    );
    let requests = server.join().unwrap();
    assert!(
        requests
            .iter()
            .all(|request| !request.line.starts_with("POST /_aliases"))
    );

    let reassigned = r#"{"other":{"aliases":{"movies":{}}}}"#;
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, reassigned),
            (200, &task_success),
            (200, reassigned),
            (200, r#"{"acknowledged":true}"#),
            (200, reassigned),
            (404, "{}"),
            (404, "{}"),
            (404, "{}"),
        ],
    );
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed_update()).unwrap();
    assert!(
        task.finish()
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("changed before cutover")
    );
    assert!(
        server
            .join()
            .unwrap()
            .iter()
            .all(|request| !request.line.starts_with("POST /_aliases"))
    );
}

#[tokio::test]
async fn finishing_an_update_rejects_an_alias_reassigned_after_promotion() {
    // IndexAddressedTest::test_finished_update_rejects_a_subsequent_alias_target
    let dest = r#"{"dest":{"aliases":{"movies":{}}}}"#;
    let reassigned = r#"{"other":{"aliases":{"movies":{}},"mappings":{},"settings":{}}}"#;
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, dest),
            (404, r#"{"error":{"type":"index_not_found_exception"}}"#),
            (200, reassigned),
        ],
    );
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed_update()).unwrap();
    let error = task.finish().await.err().unwrap();
    assert!(
        error.to_string().contains("alias 'movies' no longer points to 'dest'"),
        "{error}"
    );
    assert!(
        server
            .join()
            .unwrap()
            .iter()
            .all(|request| request.line.starts_with("GET "))
    );
}

#[tokio::test]
async fn rebuild_does_not_delete_when_alias_or_ownership_cannot_be_read() {
    // IndexAddressedTest::test_rebuild_rejects_an_unexpected_alias_lookup_status
    // IndexAddressedTest::test_rebuild_does_not_delete_a_source_if_retirement_cannot_be_confirmed
    // IndexAddressedTest::test_abort_reports_an_unexpected_marker_lookup_status
    let pending = pending_rebuild(&["source"]);
    let name = "movies_20241103015959000000";
    let promoted = json!({name: {"aliases": {"movies": {}}}}).to_string();
    let missing_alias = r#"{"error":{"type":"aliases_not_found_exception"}}"#;
    for (abort, replies) in [
        (false, vec![(204, "")]),
        (false, vec![(200, promoted.as_str()), (204, "")]),
        (true, vec![(404, missing_alias), (204, "")]),
    ] {
        let mut responses = vec![(200, pending.as_str())];
        responses.extend(replies);
        let (client, server) = fixture(Engine::Elasticsearch, &responses);
        let rebuild = client.rebuilding("movies").await.unwrap().unwrap();
        let error = if abort {
            rebuild.abort().await.unwrap_err()
        } else {
            rebuild.finish(0).await.err().unwrap()
        };
        assert!(matches!(error, Error::InvalidResponse(_) | Error::Engine(_)), "{error}");
        assert!(
            server
                .join()
                .unwrap()
                .iter()
                .all(|request| !request.line.starts_with("DELETE "))
        );
    }
}

#[tokio::test]
async fn resolving_a_managed_alias_keeps_physical_name_and_raw_settings() {
    // IndexAddressedTest::an_aliased_index_from_raw_keeps_the_alias
    // IndexAddressedTest::test_aliased_index_requires_an_alias_in_the_payload
    // IndexAddressedTest::settings_from_raw_keeps_the_pipeline_and_config
    // IndexAddressedTest::test_settings_restore_their_own_raw_payload
    // IndexAddressedTest::a_physical_index_named_01_is_not_the_alias_1
    let aliased = r#"{"01":{"aliases":{"1":{}},"settings":{"index":{"number_of_shards":"3","number_of_replicas":"0","default_pipeline":"ingest","refresh_interval":"30s","max_ngram_diff":"3"}},"mappings":{"properties":{"title":{"type":"text"}}}}}"#;
    let physical = r#"{"01":{"aliases":{},"settings":{},"mappings":{}}}"#;
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, aliased), (200, physical)]);
    let index = client.managed_index("1").await.unwrap().unwrap();
    assert_eq!(index.alias(), "1");
    assert_eq!(index.metadata().name, "01");
    let debug = format!("{index:?}");
    assert!(debug.contains("01") && !debug.contains("ingest"));
    let definition = index.metadata().definition().unwrap();
    assert_eq!(
        definition.settings(),
        &json!({
            "number_of_shards":3,"number_of_replicas":0,"default_pipeline":"ingest",
            "refresh_interval":"30s","max_ngram_diff":"3",
        })
        .as_object()
        .unwrap()
        .clone()
    );
    let zero = sigmie::engine::IndexDefinition::new(&json!({"index":{"default_pipeline":"0"}}), &json!({})).unwrap();
    assert_eq!(zero.settings()["default_pipeline"], "0");
    assert!(matches!(client.managed_index("01").await, Err(Error::Lifecycle(_))));
    assert_eq!(
        server
            .join()
            .unwrap()
            .iter()
            .map(|request| request.line.as_str())
            .collect::<Vec<_>>(),
        ["GET /1 HTTP/1.1", "GET /01 HTTP/1.1"]
    );
}

#[tokio::test]
async fn synchronous_update_rejects_an_alias_reassigned_after_cutover() {
    // IndexAddressedTest::test_sync_update_detects_a_later_alias_cutover
    // IndexUpdateTest::test_lifecycle_sync_update_rejects_a_superseded_destination
    let mut owner = String::new();
    let mut destination = String::new();
    let mut lock = String::new();
    let mut copy_alias = String::new();
    let mut blocked = false;
    let mut polls = 0;
    let mut promoted = false;
    let (endpoint, server) = serve_requests(60, move |request| {
        let mut words = request.line.split_whitespace();
        let method = words.next().unwrap();
        let path = words.next().unwrap().split('?').next().unwrap();
        let ack = json!({"acknowledged":true,"shards_acknowledged":true});
        let body = match (method, path) {
            ("GET", "/movies") if promoted => json!({"other":{"aliases":{"movies":{}},"mappings":{},"settings":{}}}),
            ("GET", "/source") if promoted => json!({"source":{"aliases":{"survivor":{}}}}),
            ("GET", "/movies" | "/source") => {
                let mut aliases = json!({"movies":{}});
                if !owner.is_empty() {
                    aliases[&owner] = json!({"is_hidden":true});
                }
                json!({"source":{"aliases":aliases,"settings":{"index":{"uuid":"source-uuid","blocks":{"write":blocked}}},"mappings":{}}})
            }
            ("GET", "/_alias/movies") => json!({"source":{"aliases":{"movies":{}}}}),
            ("GET", path) if path.starts_with("/.sigmie-update-abandoned-") => {
                return (404, "", br#"{"error":{"type":"index_not_found_exception"}}"#.to_vec());
            }
            ("PUT", path) if path.starts_with("/movies_") && !path.ends_with("/_settings") => {
                destination = path[1..].into();
                ack
            }
            ("POST", "/_aliases") if owner.is_empty() => {
                owner = request.json()["actions"][0]["add"]["alias"].as_str().unwrap().into();
                lock = request.json()["actions"][1]["add"]["alias"].as_str().unwrap().into();
                copy_alias = request.json()["actions"][2]["add"]["alias"].as_str().unwrap().into();
                ack
            }
            ("GET", path) if path == format!("/{lock}") => {
                json!({destination.clone():{"aliases":{lock.clone():{"is_hidden":true,"is_write_index":true},copy_alias.clone():{"is_hidden":true,"is_write_index":true}},"mappings":{},"settings":{"index":{"uuid":"destination-uuid"}}}})
            }
            ("GET", path) if path == format!("/{destination}/_settings") => {
                json!({destination.clone():{"settings":{"index":{"uuid":"destination-uuid"}}}})
            }
            ("PUT", path) if path.ends_with("/_block/write") => {
                blocked = true;
                ack
            }
            ("PUT", path) if path.ends_with("/_settings") || path.ends_with("/_mapping") => ack,
            ("POST", "/source/_refresh") => json!({"_shards":{"failed":0}}),
            ("POST", "/_reindex") => {
                assert!(request.line.contains("wait_for_completion=false"));
                assert!(request.line.contains("require_alias=true"));
                assert_eq!(request.json()["dest"]["index"], copy_alias);
                json!({"task":"node:4"})
            }
            ("GET", "/_tasks/node%3A4") => {
                assert!(request.line.contains("wait_for_completion=true&timeout=1s"));
                polls += 1;
                if polls < 36 {
                    json!({"completed":false})
                } else {
                    json!({
                        "completed":true,
                        "task":{
                            "action":"indices:data/write/reindex",
                            "description":format!("reindex from [source] to [{copy_alias}]"),
                        },
                        "response":{"failures":[],"timed_out":false},
                    })
                }
            }
            ("POST", "/_aliases") => {
                assert!(
                    request.json()["actions"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|action| action["add"]["alias"] == "movies" && action["add"]["index"] == destination)
                );
                promoted = true;
                ack
            }
            _ => panic!("unexpected wire request {}", request.line),
        };
        (200, "", body.to_string().into_bytes())
    });
    let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
    let mut index = client.managed_index("movies").await.unwrap().unwrap();
    let definition = sigmie::engine::IndexDefinition::new(&json!({"number_of_replicas":0}), &json!({})).unwrap();
    let error = index.update(&definition).await.err().unwrap();
    assert!(
        error.to_string().contains("alias 'movies' no longer points to"),
        "{error}"
    );
    assert!(
        server
            .join()
            .unwrap()
            .iter()
            .all(|request| !request.line.starts_with("DELETE "))
    );
}

#[tokio::test]
async fn rebuild_resume_excludes_the_live_destination_from_retirement() {
    // IndexAddressedTest::test_rebuild_finish_never_deletes_the_destination_from_a_retirement_list
    let name = "movies_20241103015959000000";
    let pending = pending_rebuild(&[name]);
    let live = json!({name:{"aliases":{"movies":{}},"mappings":{},"settings":{}}}).to_string();
    let (client, server) = fixture(Engine::Elasticsearch, &[(200, &pending), (200, &live), (200, &live)]);
    let rebuild = client.rebuilding("movies").await.unwrap().unwrap();
    let finished = rebuild.finish(0).await.unwrap();
    assert_eq!(finished.metadata().name, name);
    assert_eq!(
        server
            .join()
            .unwrap()
            .iter()
            .map(|request| request.line.as_str())
            .skip(1)
            .collect::<Vec<_>>(),
        ["GET /_alias/movies HTTP/1.1", "GET /movies HTTP/1.1"]
    );
}

#[tokio::test]
async fn slower_rebuild_remains_pending_if_a_newer_generation_has_taken_the_alias() {
    // IndexAddressedTest::a_slower_rebuild_leaves_its_index_behind
    let pending = pending_rebuild(&["old"]);
    let other = r#"{"fast":{"aliases":{"movies":{}}}}"#;
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[(200, &pending), (200, other), (200, other), (200, &pending)],
    );
    let slow = client.rebuilding("movies").await.unwrap().unwrap();
    assert!(
        slow.finish(1)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("changed before cutover")
    );
    assert_eq!(client.rebuilding("movies").await.unwrap().unwrap().name(), slow.name());
    assert!(
        server
            .join()
            .unwrap()
            .iter()
            .all(|request| request.line.starts_with("GET "))
    );
}

#[tokio::test]
async fn packed_update_retains_task_identity_and_hits_poll_limit() {
    // IndexUpdateTest::index_update_task_pack_unpack_and_timeout_paths_after_elasticsearch_hit
    let live = r#"{"source":{"aliases":{"movies":{}}}}"#;
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, r#"{"completed":false}"#),
            (200, live),
            (200, r#"{"completed":false}"#),
        ],
    );
    let mut originally = packed_update();
    originally.as_object_mut().unwrap().remove("owns_update_lock");
    originally["requested_replicas"] = json!(2);
    for (field, invalid) in [
        ("source", json!("source,*")),
        ("dest", json!("source")),
        ("dest", json!("DEST")),
        ("dest", json!("<index-{now/d}>")),
        ("old_alias", json!(marker("update-lock", "source"))),
        ("new_alias", json!("some?alias")),
        ("owns_update_lock", json!("true")),
    ] {
        let mut malformed = originally.clone();
        malformed[field] = invalid;
        assert!(matches!(
            sigmie::engine::IndexUpdateTask::unpack(client.clone(), &malformed),
            Err(Error::InvalidInput(_))
        ));
    }
    let original = sigmie::engine::IndexUpdateTask::unpack(client.clone(), &originally).unwrap();
    let debug = format!("{original:?}");
    assert!(debug.contains(original.destination()) && !debug.contains(original.task_id()));
    let packed = original.pack();
    assert!(packed.get("owns_update_lock").is_none());
    for field in ["source", "dest", "old_alias", "new_alias", "requested_replicas", "task"] {
        assert_eq!(packed[field], originally[field]);
    }
    let restored = sigmie::engine::IndexUpdateTask::unpack(client, &packed).unwrap();
    assert!(!restored.is_completed().await.unwrap());
    let error = restored.wait_and_finish(1).await.err().unwrap();
    assert!(error.to_string().contains("still running after 1 polls"));
    assert!(
        server
            .join()
            .unwrap()
            .iter()
            .all(|request| request.line.starts_with("GET "))
    );
}

#[tokio::test]
async fn rebuild_defers_read_only_allow_delete_until_after_alias_cutover() {
    let mut dest = String::new();
    let mut swapped = false;
    let mut restored_block = false;
    let (endpoint, server) = serve_requests(16, move |request| {
        let raw = request.line.split_whitespace().collect::<Vec<_>>();
        let (method, path) = (raw[0], raw[1].split('?').next().unwrap());
        let response = match (method, path) {
            ("GET", "/_alias/movies") if !swapped => {
                json!({"source":{"aliases":{"movies":{"is_write_index":true}}}})
            }
            ("GET", "/_alias/movies") => {
                json!({dest.clone():{"aliases":{"movies":{"is_write_index":true}}}})
            }
            ("GET", "/movies_*") => json!({}),
            ("PUT", p) if p.starts_with("/movies_") && !p.ends_with("/_settings") => {
                dest = p[1..].into();
                assert_eq!(request.json()["settings"]["blocks.read_only_allow_delete"], false);
                json!({"acknowledged":true,"shards_acknowledged":true})
            }
            ("GET", "/source") => {
                let aliases = if swapped {
                    json!({marker("retired", &dest):{"is_hidden":true}})
                } else {
                    json!({"movies":{"is_write_index":true}})
                };
                json!({"source":{"aliases":aliases,"settings":{"index":{"uuid":"src-uuid"}},"mappings":{}}})
            }
            ("POST", p) if p == format!("/{dest}/_refresh") => json!({"_shards":{"total":1,"successful":1,"failed":0}}),
            ("GET", p) if p == format!("/{dest}/_count") => json!({"count":1,"_shards":{"total":1,"successful":1}}),
            ("PUT", p) if p == format!("/{dest}/_settings") && !swapped => {
                assert!(
                    request.json().get("blocks.read_only_allow_delete").is_none(),
                    "blocks.read_only_allow_delete must not be restored before cutover"
                );
                json!({"acknowledged":true})
            }
            ("POST", "/_aliases") => {
                assert!(!restored_block, "metadata block cannot precede alias cutover");
                swapped = true;
                json!({"acknowledged":true})
            }
            ("DELETE", "/source") => json!({"acknowledged":true}),
            ("GET", "/movies") => {
                json!({dest.clone():{"aliases":{"movies":{"is_write_index":true}},"settings":{"index":{"uuid":"dst-uuid"}},"mappings":{}}})
            }
            ("PUT", p) if p == format!("/{dest}/_settings") && swapped => {
                assert_eq!(request.json(), json!({"index":{"blocks.read_only_allow_delete":true}}));
                restored_block = true;
                json!({"acknowledged":true})
            }
            _ => panic!("unexpected wire request: {} {}", method, path),
        };
        (200, "", response.to_string().into_bytes())
    });
    let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
    let definition = sigmie::engine::IndexDefinition::new(
        &json!({"number_of_replicas":0,"blocks.read_only_allow_delete":true}),
        &json!({}),
    )
    .unwrap();
    let rebuild = client.start_rebuild("movies", &definition).await.unwrap();
    let promoted = rebuild.finish(1).await.unwrap();
    assert_eq!(
        promoted.metadata().raw["settings"]["index"]["blocks"]["read_only_allow_delete"],
        "true"
    );
    let requests = server.join().unwrap();
    let cutover_pos = requests
        .iter()
        .position(|r| r.line.starts_with("POST /_aliases"))
        .unwrap();
    let block_pos = requests
        .iter()
        .position(|r| {
            r.line.contains("/_settings") && r.json() == json!({"index":{"blocks.read_only_allow_delete":true}})
        })
        .unwrap();
    assert!(block_pos > cutover_pos);
}

#[tokio::test]
async fn claim_external_promotion_rolls_back_lock_aliases_when_writes_reopen() {
    let mut packed = packed_update();
    packed.as_object_mut().unwrap().remove("owns_update_lock");
    let task_id = packed["task"].as_str().unwrap();
    let owner = marker("update-external", &format!("{task_id}\0dest"));
    let lock = marker("update-lock", "source");
    let task_done = completed_update(json!({"failures":[],"timed_out":false,"created":1,"total":1}));
    let source_blocked =
        json!({"source":{"aliases":{"movies":{}},"settings":{"index":{"blocks":{"write":"true"}}},"mappings":{}}})
            .to_string();
    let source_reopened = json!({"source":{"aliases":{"movies":{},owner.clone():{"is_hidden":true}},"settings":{"index":{"blocks":{"write":"false"}}},"mappings":{}}}).to_string();
    let dest_empty = r#"{"dest":{"aliases":{},"settings":{},"mappings":{}}}"#;
    let old = r#"{"source":{"aliases":{"movies":{}}}}"#;
    let (client, server) = fixture(
        Engine::Elasticsearch,
        &[
            (200, old),
            (200, &task_done),
            (200, old),
            (200, dest_empty),
            (200, &source_blocked),
            (200, r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#),
            (200, r#"{"count":1,"_shards":{"total":1,"successful":1}}"#),
            (200, r#"{"count":1,"_shards":{"total":1,"successful":1}}"#),
            (200, r#"{"acknowledged":true}"#),
            (200, &source_reopened),
            (200, r#"{"acknowledged":true}"#),
        ],
    );
    let task = sigmie::engine::IndexUpdateTask::unpack(client, &packed).unwrap();
    let error = task.finish().await.unwrap_err();
    assert!(error.to_string().contains("writes reopened"));
    let requests = server.join().unwrap();
    let rollback = requests.last().unwrap();
    assert_eq!(rollback.line, "POST /_aliases HTTP/1.1");
    assert_eq!(
        rollback.json(),
        json!({
            "actions": [
                {"remove": {"index": "source", "alias": owner, "must_exist": true}},
                {"remove": {"index": "dest", "alias": lock, "must_exist": true}}
            ]
        })
    );
}

#[tokio::test]
async fn failed_claim_and_settings_read_delete_unclaimed_destination_index() {
    // Case 1: start_update fails at claim (409) -> unclaimed destination is deleted.
    let mut dest1 = String::new();
    let (endpoint, server) = serve_requests(6, move |request| {
        let raw = request.line.split_whitespace().collect::<Vec<_>>();
        let (method, path) = (raw[0], raw[1].split('?').next().unwrap());
        let mut status = 200;
        let response = match (method, path) {
            ("GET", "/movies") | ("GET", "/source") => {
                json!({"source":{"aliases":{"movies":{}},"settings":{"index":{"uuid":"src-uuid"}},"mappings":{}}})
            }
            ("PUT", p) if p.starts_with("/movies_") => {
                dest1 = p[1..].into();
                json!({"acknowledged":true,"shards_acknowledged":true})
            }
            ("POST", "/_aliases") => {
                status = 400;
                json!({"error":{"type":"illegal_state_exception","reason":"lock already held"}})
            }
            ("GET", p) if p == format!("/{dest1}") => {
                let res = marker("update-unclaimed", &dest1);
                json!({dest1.clone():{"aliases":{res:{"is_hidden":true}},"settings":{},"mappings":{}}})
            }
            ("DELETE", p) if p == format!("/{dest1}") => json!({"acknowledged":true}),
            _ => panic!("unexpected wire request: {} {}", method, path),
        };
        (status, "", response.to_string().into_bytes())
    });
    let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
    let index = client.managed_index("movies").await.unwrap().unwrap();
    let definition = sigmie::engine::IndexDefinition::new(&json!({"number_of_replicas":0}), &json!({})).unwrap();
    assert_eq!(index.start_update(&definition).await.err().unwrap().status(), Some(400));
    let requests = server.join().unwrap();
    assert!(requests.iter().any(|r| r.line.starts_with("DELETE /movies_")));

    // Case 2: update_as fails at get_index_settings -> unclaimed destination is deleted.
    let mut dest2 = String::new();
    let (endpoint, server) = serve_requests(7, move |request| {
        let raw = request.line.split_whitespace().collect::<Vec<_>>();
        let (method, path) = (raw[0], raw[1].split('?').next().unwrap());
        let mut status = 200;
        let response = match (method, path) {
            ("GET", "/movies") | ("GET", "/source") => {
                json!({"source":{"aliases":{"movies":{}},"settings":{"index":{"uuid":"src-uuid"}},"mappings":{}}})
            }
            ("PUT", p) if p.starts_with("/movies_") => {
                dest2 = p[1..].into();
                json!({"acknowledged":true,"shards_acknowledged":true})
            }
            ("GET", p) if p == format!("/{dest2}/_settings") => {
                status = 503;
                json!({"error":{"type":"unavailable_shards_exception"}})
            }
            ("GET", p) if p == format!("/{dest2}") => {
                let res = marker("update-unclaimed", &dest2);
                json!({dest2.clone():{"aliases":{res:{"is_hidden":true}},"settings":{},"mappings":{}}})
            }
            ("DELETE", p) if p == format!("/{dest2}") => json!({"acknowledged":true}),
            _ => panic!("unexpected wire request: {} {}", method, path),
        };
        (status, "", response.to_string().into_bytes())
    });
    let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
    let mut index = client.managed_index("movies").await.unwrap().unwrap();
    assert_eq!(index.update(&definition).await.err().unwrap().status(), Some(503));
    let requests = server.join().unwrap();
    assert!(requests.iter().any(|r| r.line.starts_with("DELETE /movies_")));
}
