# Walkup Wiki

Walkup Wiki is Walkup Studio’s private team wiki at `wiki.walkup.studio`. The release builds the server, import worker, and browser client from pinned source.

## Studio templates

Use the **+** beside a space or document in the Wiki sidebar. Choose **Studio templates**, select a category, and pick a template to create an editable document or grid under that parent.

The [catalog](deploy/wiki/studio-templates.json) supplies the native starter content. To replay the browser build locally, apply the pinned web patches in [workflow order](.github/workflows/walkup-wiki.yml) and run `node deploy/wiki/prepare-studio-picker.mjs "$web_source"` from this repository before compiling the web client. The generated index contains only the picker labels, descriptions, layouts, categories, and IDs.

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

## Source and licensing

See [LICENSE](LICENSE) for the license and [the release workflow](.github/workflows/walkup-wiki.yml) for the pinned browser client source.
