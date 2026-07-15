# Repository Guidelines

## Project Structure & Module Organization

PostGhost is a Rust workspace with three crates:

| Crate | Path | Purpose |
|-------|------|---------|
| `postghost` | `crates/postghost` | Core domain model — content, platforms, scheduling, workflow |
| `postghost-server` | `crates/postghost-server` | HTTP server (Axum) with REST API, Iris integration, storage |
| `postghost-cli` | `crates/postghost-cli` | Binary entry point — CLI commands + server launcher |

```
crates/
├── postghost/          # Domain types (no I/O, no framework deps)
│   └── src/
│       ├── content.rs     # Content, Draft, ContentFormat, PlatformVariant
│       ├── platform.rs    # Platform enum, PlatformSpec
│       ├── schedule.rs    # Schedule, ScheduleStatus
│       └── workflow.rs    # WorkflowState, WorkflowTransition
├── postghost-server/   # HTTP server + Iris client
│   └── src/
│       ├── api.rs          # Axum routes
│       ├── config.rs       # Server config (file + env vars)
│       ├── iris.rs         # Iris HTTP API client
│       ├── storage.rs      # Storage trait (SQLite impl TBD)
│       └── lib.rs          # Server entry point
└── postghost-cli/      # CLI binary
    └── src/
        ├── cli.rs          # Clap command definitions
        └── main.rs         # Entry point, dispatch
```

A Tauri 2.0 frontend (`apps/desktop/`) will be added for the web/mobile UI. The Go server serves the API; Tauri wraps a web frontend that consumes it.

## Architecture: PostGhost ↔ Iris

- **Iris** = unified messaging server (transport layer, provider abstraction)
- **PostGhost** = content development layer (drafts, formatting, scheduling, publishing)
- PostGhost calls Iris's HTTP API to publish content to platforms
- PostGhost does NOT implement platform providers directly

## Build, Test, and Development Commands

```bash
cargo build                    # Build all crates
cargo build --release          # Optimized build
cargo test                     # Run all tests
cargo test -p postghost        # Test a specific crate
cargo fmt                      # Format code
cargo fmt -- --check           # Check formatting (CI enforced)
cargo clippy                   # Lint
cargo clippy -- -D warnings    # Lint strict (CI enforced)
cargo run -- serve             # Start the server
cargo run -- draft --title "Hello" --body "World"  # Create a draft
cargo run -- doctor            # Health check
```

## Coding Style & Naming Conventions

- Follow standard Rust formatting (`cargo fmt` is enforced in CI)
- Module-level docs at top of `lib.rs` and `main.rs`
- Public types derive `Debug, Clone, Serialize, Deserialize` where appropriate
- Serde rename to `snake_case` for all enums used in API responses
- Error handling: `anyhow` for applications, `thiserror` for library errors
- No `unwrap()` or `expect()` in production code paths — use `?` and proper error types

## Testing Guidelines

- Unit tests live in `#[cfg(test)] mod tests` blocks within each module
- Integration tests go in `tests/` directory at crate root
- Test domain logic in `postghost` crate — no I/O mocking needed
- Test API endpoints in `postghost-server` with Axum's test utilities

## Commit & Pull Request Guidelines

- Conventional Commits: `feat:`, `fix:`, `docs:`, `refactor:`, `test:`, `chore:`
- Scope when useful: `feat(server): add content creation endpoint`
- One logical change per commit
- PRs must pass: `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`
- PRs require all CI checks green before merge

## Security & Configuration

- Never store secrets in source files — use environment variables
- Config precedence: CLI flags > env vars (`POSTGHOST__*`) > config file > defaults
- Pre-commit hooks (lefthook + gitleaks) scan for leaked secrets on every commit
- The Iris API URL is the only external dependency — configure via `POSTGHOST__IRIS_URL`

## Configuration

PostGhost loads config from (in priority order):

1. **CLI flags** (`--host`, `--port`)
2. **Environment variables** (`POSTGHOST__HOST`, `POSTGHOST__PORT`, `POSTGHOST__IRIS_URL`)
3. **Config file** (`config/postghost.yaml` or `.toml`)
4. **Built-in defaults** (host: `0.0.0.0`, port: `8092`, iris_url: `http://localhost:8090`)
