# Walkup Wiki development console

The development console is available through the legacy local Compose stack. The [Wiki release on Kit](../README.md#running-on-kit) uses the browser client and Google sign-in.

## Partial local environment

- Go to the repository root.
- Start running locally dependency servers: `docker compose --file docker-compose-dev.yml up -d`
- Start SQLX migrations `cargo sqlx database create && cargo sqlx migrate run && cargo sqlx prepare --workspace`
- Start the Wiki API with `cargo run`.
- Open the `admin_frontend` directory.
- Run `cargo watch -x run -w .`, this watch for source changes, rebuild and rerun the app.

## Full Local Integration Environment

- Start the whole stack: `docker compose up -d`
- Go to [web server](http://localhost)
- After editing source files, do `docker compose up -d --no-deps --build admin_frontend`
- You might need to add `--force-recreate` flag for non build changes to take effect

## Google Workspace Directory preview

In the development console, sign in with a GoTrue `supabase_admin` account and open
**Directory** from **Wiki Admin**. **Sync directory** refreshes a preview of
`walkup.studio` Workspace accounts. It displays names, primary email addresses,
and Google account status. Google user IDs match entries across runs, including
after an email rename. The preview uses its own Redis record. Wiki invitations,
membership, roles, and content permissions continue to use their existing paths.

The preview starts unconfigured. For an approved live-data check in an isolated
environment, point `WIKI_DIRECTORY_TOKEN_FILE` at a read-only mount containing
an unexpired Google access token issued to an existing authorized Workspace
Directory reader. The minimum Google scope is
`https://www.googleapis.com/auth/admin.directory.user.readonly`.
Restrict the file to the console service identity and replace it atomically when
rotating the token. The console rereads it at the start of each sync.

Every page must succeed before a new preview is published. A failed attempt
keeps the previous roster and its last successful sync time. Use **Sync directory**
again after correcting a credential or connectivity error.

The focused integration test uses synthetic GoTrue and Directory responses plus
a disposable local Redis. Run it from the repository root:

```sh
cargo test --locked -p admin_frontend --bin admin_frontend admin_directory_sync -- --ignored
```

If `redis-server` is outside `PATH`, set `WIKI_DIRECTORY_TEST_REDIS_SERVER` to
its executable path.

The Kit deployment currently runs the Wiki browser client and Google sign-in.
Exposing this console on Kit requires a separate rollout decision and an approved
admin sign-in path. The existing Google sign-in allowlist and Workspace access
rules are independent of this preview.

