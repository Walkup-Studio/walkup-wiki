# Recover imported people fields

This one-time operation covers 54 databases and 1,149 rows from the reviewed import. It restores 1,572 blank text cells using 1,823 references to 18 active Directory accounts and 1,376 historical references to 22 names. It preserves order and original attribution. Only labels and source metadata are written. No Wiki identities, mentions, invitations or sharing changes are created.

## Before enabling

Keep the optional overlay off during ordinary operation. Use an approved Wiki release and test with isolated data before considering activation on Kit. The signed-in owner must be the configured Directory owner and the sole workspace member, guests included. Pending invitations, active invite codes or published pages block the operation. Every reviewed Google ID and name must match an active, unarchived entry in the last hour's Ops snapshot.

Use a private JSON plan generated from the reviewed source-to-Wiki mapping. Protect it with mode 0600 in a private directory. Never include it in a pilot bundle or upload it through the browser.

- `workspace_id` is the target Wiki workspace UUID.
- `staff` maps stable Google account IDs to reviewed labels. Only the 18 approved identities belong here.
- `rows` maps Wiki row UUIDs to `db` and `view` UUIDs, the original 32-hex-digit Notion `page`, source row `index`, and `fields` mapping each exact column name to an ordered array of labels. The optional `unnamed` flag is limited to the reviewed four-column layout.
- Omit `field_ids` for discovery. A later reviewed plan can include a map from each database UUID to its column names and corresponding live field IDs.

For an approved activation, set `WIKI_PEOPLE_PLAN_HOST_FILE` to the absolute private file path and `WIKI_PEOPLE_PLAN_SHA256` to its lowercase SHA-256 digest. Include `compose.people-restore.yml` after `compose.directory.yml`. Only Cloud receives the read-only plan. The API rejects an absent, changed or oversized plan. Removing the people overlay and recreating Cloud disables both operations.

## Owner review

1. Pause edits and allow pending changes to save. Open **Wiki Admin → Directory → Review people fields**. Download the backup privately. It contains complete native database and row records for this scope, including other cells. Pages, attachments and the rest of the workspace are outside the backup.
2. Review the field IDs against the intended import columns. IDs can change between rehearsals. If column identity is uncertain, stop. Never approve IDs solely because the names match. Without an exact reviewed mapping, only backup is available.
3. After separate approval of the mapped plan and its new digest, take a **fresh** backup. Confirm the file saved and retain the original. A browser download prompt alone cannot establish that the file was saved.
4. Confirm paused editing and choose **Restore people fields** once. Keep the backup until a new read confirms zero remaining cells and the original inventory. Check representative current and historical labels, membership including guests, pending invites, invite codes and publishing separately.
5. Disable the overlay. Keep any recovery work separate and reviewed. The application has no general-purpose snapshot upload or overwrite route.

## Safety and failure handling

`GET /api/workspace/{workspace_id}/people-restore/backup` waits for the standard persistence worker by returning a pending result while edits remain in the stream. It reads persisted records and checks for disagreement with cached data. `POST …/apply` accepts only the plan and snapshot digests. It rereads and validates the complete scope, skips exact matches, and refuses altered fields or unexpected metadata. The operation uses short PostgreSQL share locks on access tables and source rows during dispatch. Access changes elsewhere on this instance may briefly wait. Redis checks the workspace stream version and time limit before adding standard row updates.

The stream and storage have separate failure modes. A lost response or interrupted batch can leave some updates saved. The UI retries pending reads for up to two minutes and never automatically repeats a write. Use **Check again** to inspect durable state. Investigate conflicts before taking a new backup. Never replay an old snapshot over newer work.

## Local checks

Run `cargo test --locked -p wiki-cloud --lib -- api::workspace::directory::tests api::workspace::people_restore` and `cargo test --locked -p wiki-collaborate --lib directory_tests`. The optional tests below are selected explicitly with `cargo test --locked -p wiki-cloud --lib TEST_NAME -- --ignored`.

- `postgres_sole_owner_and_storage_guards` uses `WIKI_PEOPLE_TEST_SOCKET`, a disposable PostgreSQL socket directory on port 5432, temporary tables and the local postgres test role.
- `competing_batches_and_delayed_dispatch` uses `WIKI_PEOPLE_REDIS_SOCKET`, a disposable Redis 7 Unix socket file.
- `offline_replay` uses `WIKI_PEOPLE_FIXTURE_DIR` containing the private unpinned `owner-plan.json`, original encoded records under `fixture/<uuid>`, and previously reviewed base64 records by row UUID in `offline.json`. No network access is needed.

Apply the web patch after the Directory patch on the pinned client and run its OwnerDirectory test suite. Browser fixtures should cover both the backup-only and confirmed mappings, denied access, interrupted responses and a pending read followed by verification.
