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

