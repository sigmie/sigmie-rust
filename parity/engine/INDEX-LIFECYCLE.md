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

A blocking update records its definition and source identity on the new
generation before submitting its reindex task. The engine copies through a
hidden write alias unique to that attempt. The alias contains an uppercase
letter, so a later reindex batch cannot auto-create an index under that name.
Sigmie polls in one-second waits and records completion before switching the
live alias.

If the submission reply or task result is lost, the caller can finish in the
same call. After a process restart, call `update` with the same alias and
definition. Recovery revokes the old write alias and transfers ownership in
one alias request. It copies into a fresh generation before promoting it.
Sigmie attempts cancellation after the alias request revokes the stale
attempt's ownership. It checks that the task is still running and describes
a reindex from the expected physical source to the old copy target. The
task ID comes from the recovery record or from the acknowledgement in memory
if writing the checkpoint failed. A competing claim cannot promote its
generation after losing ownership.

One call replaces at most one ambiguous copy. If the engine remains
unavailable, the call returns an error and a later call can resume.
An explicit rejection, such as HTTP 429 or a structured engine error, returns
the original error without allocating a replacement in the same call. Sigmie
releases the claim, restores source writes unless they were already blocked,
and removes the failed destination after revoking its copy alias.
For updates interrupted on older versions, stop the old client before
resuming with the new one. Recovery preserves destinations addressed by
physical name or by a lowercase copy alias. In the latter case it disables
writes through the old alias.

Retirement checks the source marker and UUID before deleting by physical name.
When the destination needs metadata blocks, Sigmie keeps the retired source
until those settings are restored. An admin can clear the blocks after
retirement and start another update.
Coordinate physical index changes with lifecycle operations, since the engine
handles the metadata read and the delete as separate requests.

Persist updates started with `start_update` using `pack`. The `rebuilding` method
finds manual rebuilds while their pending alias exists.

An update packed without `owns_update_lock` resumes an existing reindex task.
Block source writes and refresh the source before starting a full copy. Rust
checks the completed task's physical indices and the document counts before
cutover. Terminal failure restores writes when the named source still serves
its alias and no other update holds the lock. Recovery keeps pre-existing write
blocks.

Physical generations use a UTC timestamp with microsecond precision. Long and
mixed-case aliases use PHP's SHA-256 prefix. The process clock allocates unique
timestamps within a process. The engine rejects a conflicting physical name
from a different process.

Serverless setting omission has HTTP fixture coverage. The live suite uses
disposable Elasticsearch and OpenSearch clusters. It exercises index names
under a unique test prefix and deletes them individually. See [Run](README.md#run).

Rebuild hook alias names are verified through the [collection hook contract](../collection/cases.tsv).

## Upstream coverage

The [engine case ledger](cases.tsv) links the 411 upstream transport, resource,
builder, lifecycle, and PIT planner cases to Rust checks or language-specific
behavior. Native lifecycle checks use HTTP fixtures for races and failure
responses and disposable Elasticsearch and OpenSearch indices for live cutovers.

The Elasticsearch replay restores named analysis components and compares
effective settings and mappings against [captured PHP definitions](index-definitions.jsonl).
It also checks expected analysis tokens and updates 11 captured before-and-after
definitions through the public managed index API.

See the [named index facade ledger](facade.tsv) for application-level lifecycle
and schema cases.
