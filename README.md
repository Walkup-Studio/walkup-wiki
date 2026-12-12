# Walkup Wiki

Walkup Wiki is Walkup Studio’s private team wiki at `wiki.walkup.studio`. The release builds the server, import worker, and browser client from pinned source.

## Running on Kit

The [Wiki pilot workflow](.github/workflows/walkup-wiki.yml) builds a specific Git revision, imports a public Notion sample, exercises staff and attachment permissions, and checks the Google-only gateway and Rust dependencies. Successful runs package the tested application images and Compose configuration as `walkup-wiki-kit-<revision>`.

Use the artifact for the approved revision. Extract it into an administrator-owned release directory and verify `REVISION` against the approved commit. The administrator supplies a mode-0600 environment file at `/etc/walkup-wiki.env` with independent hex values for `WIKI_POSTGRES_PASSWORD`, `WIKI_STORAGE_PASSWORD`, `WIKI_ADMIN_PASSWORD`, and `WIKI_JWT_SECRET`. Keep these values across releases. The Google client requires `WIKI_GOOGLE_CLIENT_ID` and `WIKI_GOOGLE_CLIENT_SECRET`, an Internal Workspace audience, and the callback `https://wiki.walkup.studio/gotrue/callback`.

During the private rollout, set `WIKI_ALLOWED_GOOGLE_EMAIL` and `WIKI_ALLOWED_GOOGLE_SUBJECT` to the owner’s verified email and existing Google subject from the active Ops staff record. Use the dedicated Wiki OAuth client in the same internal Google project as Ops. The owner signs in with the existing Walkup Google account.

Run from the release directory with access to Kit’s Docker daemon.

```sh
sha256sum --check SHA256SUMS
docker load --input images.tar.gz
export WIKI_IMAGE_TAG="$(cat REVISION)"
docker compose --project-name walkup-wiki --env-file /etc/walkup-wiki.env \
  -f compose.yml -f compose.kit.yml -f compose.runtime.yml up --no-build --detach --wait
```

The gateway listens on `127.0.0.1:18080` by default. Point the Kit HTTPS reverse proxy at that address. Verify the owner’s Google sign-in, a saved edit and attachment access in a disposable workspace. Verify denial for other identities in the isolated release tests and denial for a signed-out reader on Kit before enabling the owner’s Ops launcher or importing studio content.

The Wiki release uses `WIKI_*` configuration keys. Older environment keys still work where the same settings are supported. Existing Kit releases share the same Compose project, database, storage bucket, and session identifiers.

### Owner-only staff directory

In Ops, use the existing scheduled Workspace sync and set
`WIKI_DIRECTORY_SNAPSHOT_FILE=/var/lib/walkup-wiki-directory/directory.json`.
Provision the dedicated directory for the Ops service user with mode `0700`.
Before enabling the Wiki mount, verify that the last successful sync wrote a current
`directory.json` owned by that user with mode `0600`.

In Wiki, set `WIKI_DIRECTORY_HOST_DIR` to the absolute directory path, `WIKI_DIRECTORY_WORKSPACE_ID`
to the Walkup workspace UUID and `WIKI_DIRECTORY_OWNER_ID` to the owner's Wiki auth
UUID. Append `-f compose.directory.yml` after the runtime file in the Kit command above.
Only the Wiki API receives the read-only mount. The Google credentials stay in Ops.

Open the workspace menu and select **Wiki Admin → Directory**. A signed-in owner can
also append `?wikiAdmin=directory` to a Wiki page URL. Check the last successful sync
and compare the account list with the Ops snapshot. Access to the Wiki is managed
separately. To disable the directory, redeploy without the optional Compose file.

### Owner-only recovery of imported people fields

The [people recovery procedure](deploy/wiki/people-restore.md) covers a scoped backup,
field identity review and guarded fill of blank imported fields under **Wiki Admin → Directory**.
It is disabled by default. Keep plans and downloaded rows outside Git and release artifacts.

## Source and licensing

See [LICENSE](LICENSE) for the license and [the release workflow](.github/workflows/walkup-wiki.yml) for the pinned browser client source.
