# Walkup Wiki source and service routes

- `deploy/wiki` contains the Wiki Compose files, gateway configuration, web client patches, and release smoke tests.
- `src` contains the server API and application logic.
- `libs/client-api`, `libs/database`, and `libs/database-entity` contain the API client, persistence layer, and database data types.
- `libs/realtime` and `libs/collab-rt-entity` contain the realtime server and collaboration data types.
- `libs/gotrue` and `libs/gotrue-entity` contain the authentication client and data types.
- `services/wiki-worker` contains the import worker.
- `migrations` contains the PostgreSQL migrations.

The Kit gateway serves the web client at `/` and `/app`, the API at `/api/`, Google authentication at `/gotrue`, and workspace-scoped realtime collaboration at `/ws/v2`. Attachments and Notion uploads use the same Wiki origin. See the [Kit runbook](../README.md#running-on-kit) for the release procedure.
