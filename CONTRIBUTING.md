# Contributing to QED

For a bug report, include the page URL or API endpoint, what you expected and what happened.
If the issue concerns a verification, include the run ID and source commit. Use the
[private reporting channel](SECURITY.md) for security issues.

## Run the site locally

The development scripts expect Bash, Rust via `rustup`, and PostgreSQL 16 with `psql` on `PATH`.
If the Postgres server binaries are installed outside `/usr/lib/postgresql/16/bin`, set `PG_BIN`
to their directory.

From the repository root, with `DATABASE_URL` unset:

```sh
scripts/dev-db.sh
scripts/dev.sh seed
```

Open [the local site](http://127.0.0.1:8791). The seed command resets the development database and
loads sample records. Run `scripts/dev.sh` to keep your local data on subsequent starts. To test the
workspace, export the `DATABASE_URL` printed by `scripts/dev-db.sh`, then run:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

## Send a change

Open a pull request with the reason for the change and how you checked it. For a change that
affects verification, describe what changes in the evidence or verdict and add a regression test.
Read the [repository guidance](AGENTS.md) and [architecture notes](docs/architecture.md).
