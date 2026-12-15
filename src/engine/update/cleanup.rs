use reqwest::Method;
use serde_json::json;

use super::{abandoned_marker, index_uuid, matches_reindex, reservation_marker, update_fence};
use crate::engine::{
    Client, Error,
    definition::UPDATE_RECORD,
    lifecycle::{
        Promotion, PromotionGuard, UpdateFence, add_alias, decode_indices, lifecycle_error, remove_alias, update_lock,
    },
    transport::{Body, segment},
};

async fn discard_unclaimed(client: &Client, promotion: &Promotion) -> Result<(), Error> {
    let PromotionGuard::BlockingUpdate { destination_uuid, .. } = &promotion.guard else {
        return Ok(());
    };
    let destination = &promotion.destination;
    let reservation = reservation_marker(destination);
    if client
        .owns_index(destination, &reservation, Some(destination_uuid))
        .await?
    {
        // The claim consumes this same reservation. A delayed claim cannot commit
        // after we revoke it, even if its first response was lost.
        client
            .update_aliases(&[
                remove_alias(destination, &reservation),
                add_alias(destination, &abandoned_marker(promotion), json!({"is_hidden": true})),
            ])
            .await?;
        clean_abandoned(client, promotion, None).await?;
    }
    Ok(())
}

pub(super) async fn clean_abandoned(
    client: &Client,
    promotion: &Promotion,
    known_task: Option<(&str, &str)>,
) -> Result<(), Error> {
    let abandoned = abandoned_marker(promotion);
    let Some(indices) = client
        .get_index_with_params(&abandoned, &[("ignore_unavailable", "true")])
        .await?
    else {
        return Ok(());
    };
    for (name, raw) in decode_indices(indices)? {
        let record = &raw["mappings"]["_meta"][UPDATE_RECORD];
        let uuid = index_uuid(&raw)?;
        let aliases = raw["aliases"].as_object();
        let fence = update_fence(record)?;
        if fence == UpdateFence::Physical
            || record["dest"] != name
            || record["source"] != promotion.sources[0]
            || !matches!(&promotion.guard, PromotionGuard::BlockingUpdate { source_uuid, .. }
                if record["source_uuid"] == *source_uuid)
            || (!record["destination_uuid"].is_null() && record["destination_uuid"] != uuid)
            || !aliases.is_some_and(|aliases| {
                aliases.len() == 1
                    && aliases
                        .get(&abandoned)
                        .is_some_and(|options| options["is_hidden"] == true)
            })
        {
            return Err(lifecycle_error("abandoned update destination changed before cleanup"));
        }
        // The atomic transfer revoked its write alias. Even a late copy cannot recreate it.
        let task = known_task
            .filter(|(destination, _)| name == *destination)
            .map(|(_, id)| id)
            .or_else(|| record["task"].as_str());
        if let Some(task) = task
            && let Some(copy_alias) = fence.copy_alias(&name, uuid)
        {
            cancel_stale_task(client, task, &promotion.sources[0], &copy_alias).await;
            client.remove_owned_index(&name, &abandoned, Some(uuid)).await?;
        } else {
            client.remove_deleted_index(&name).await?;
        }
    }
    Ok(())
}

pub(super) async fn cancel_stale_task(client: &Client, task: &str, source: &str, destination: &str) {
    let Ok(id) = segment(task, false) else {
        return;
    };
    if let Ok(status) = client.task(task).await
        && status["completed"] == false
        && status["task"]["cancellable"] != false
        && status["task"]["cancelled"] != true
        && matches_reindex(&status, source, destination)
    {
        let _ = client
            .send(Method::POST, &format!("/_tasks/{id}/_cancel"), &[], Body::Empty)
            .await;
    }
}

pub(super) async fn release_update(
    client: &Client,
    promotion: &Promotion,
    unblock: bool,
    known_task: Option<&str>,
) -> Result<(), Error> {
    let source = &promotion.sources[0];
    let owner = promotion.owner().expect("managed update has a source owner");
    let lock = update_lock(source);
    let owners = client.alias_sources(&owner).await?;
    if let PromotionGuard::BlockingUpdate { source_uuid, .. } = &promotion.guard {
        if owners.len() != 1 || !owners.contains_key(source) {
            return discard_unclaimed(client, promotion).await;
        }
        let sources = client
            .verify_sources(&promotion.sources, &promotion.old_alias, Some(&owner))
            .await?;
        if sources[source]["settings"]["index"]["uuid"] != *source_uuid {
            return Err(lifecycle_error("source was replaced before releasing the update"));
        }
        promotion.verify_copy_target(client).await?;
    }
    if owners.len() == 1 && owners.contains_key(source) {
        if unblock {
            // The attempt-specific alias cannot reopen a recreated source or a later owner's source.
            match client
                .put_index_settings(&owner, &json!({"index": {"blocks.write": false}}))
                .await
            {
                Err(error) if error.kind() == Some("index_not_found_exception") => {}
                result => result?,
            }
        }
        let mut actions = vec![
            remove_alias(source, &owner),
            remove_alias(&promotion.destination, &lock),
        ];
        if let Some(alias) = promotion.copy_alias() {
            actions.push(remove_alias(&promotion.destination, &alias));
            actions.push(add_alias(
                &promotion.destination,
                &abandoned_marker(promotion),
                json!({"is_hidden": true}),
            ));
            client.update_aliases(&actions).await?;
            let task = known_task.map(|id| (promotion.destination.as_str(), id));
            return clean_abandoned(client, promotion, task).await;
        }
        match client.update_aliases(&actions).await {
            Err(error)
                if matches!(
                    error.kind(),
                    Some("aliases_not_found_exception" | "index_not_found_exception")
                ) => {}
            result => return result,
        }
    } else if known_task.is_none() {
        let reservation = reservation_marker(&promotion.destination);
        client.remove_marked_index(&promotion.destination, &reservation).await?;
    }

    if client.alias_sources(&lock).await?.contains_key(&promotion.destination) {
        match client.delete_alias(&promotion.destination, &lock).await {
            Err(error) if error.status() == Some(404) => {}
            result => result?,
        }
    }
    Ok(())
}
