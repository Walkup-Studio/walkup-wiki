# Restore properties from paired Notion exports

Run the preparation command locally with Python 3.9 or later. Use the Markdown/CSV export with its verified row map and the matching HTML export. Supply the timezone in which Notion rendered the clocks. The command checks the CSV hashes, row identities and complete row contents across the two exports. It writes a separate archive and a private review file. Use fresh output filenames.

```sh
python3 script/notion_restore/prepare.py prepared.zip html.zip restored.zip \
  --source-timezone America/New_York --review review.json
```

Import the new archive through the normal Notion import worker built from this branch. An import without the optional property manifest follows the existing CSV behavior. Keep archives, identity receipts and review files private.

- **People.** Each restored cell contains the ordered source labels and their attribution metadata. For corroborated identities, supply one or more offline Notion property receipts using `--source-witness FILE SHA256`. Receipts must identify the exact source row and property. Single-participant receipts can associate a label with its Notion user ID. Multi-participant receipts preserve the ID set independently of label order. The importer has no account or membership operations.
- **Dates.** The importer writes native date cells with time precision, ranges and the supplied timezone. All-day values also carry their source calendar date so the Wiki web client can display the same day across time zones. Archived creation and last-edit properties retain their historical values. When HTML omits a system timestamp column, pinned source witnesses can recover it if their clock values match every populated row. Check reversed source ranges before rollout.
- **Views.** Each resolvable sort is stored on a separate linked grid. A saved view with a missing filter condition is labeled accordingly when a partial sort is created. The private review file and the database metadata retain the exported rules and reasons that individual rules could not be activated. A source predicate or an authoritative mapping for an opaque property ID is needed to restore those rules.

### Corroborate missing view conditions

Keep read-only Notion receipts for the original database containers, their backing tables and the individual candidate views. The HTML notice identifies its container, which can have its own saved views. Bundle the saved receipts and pass the reported SHA-256 to the preparer.

```sh
python3 script/notion_restore/view_witness.py html.zip review.json receipts/ views.json
python3 script/notion_restore/prepare.py prepared.zip html.zip recovered.zip \
  --source-timezone America/New_York --review recovered-review.json \
  --view-witness views.json SHA256
```

The receipt directory uses `{database-id}.json` and `view-{view-id}.json` filenames with compact Notion UUIDs. Include any original property receipts used for the preceding rehearsal when rebuilding the archive. The preparer verifies the table identity, data source, exported rule signature and direct saved-view definition. It can preserve shared predicates across ambiguous candidates. A native filter requires a complete, representable expression and a verified source option or status group. The review retains unset operands, unsupported relations, candidate disagreements and unresolved sort fields. Imported active views use the Wiki grid layout.
