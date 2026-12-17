# Copilot instructions

## Project overview

`spc` is an asynchronous Rust CLI for the University of Bern ServiceNow portal. The binary is organized around three user-facing command groups:

- `login` opens Chrome through WebDriver, waits for the portal's `window.g_ck` token and `glide_user_activity` cookie, then stores them in the system keychain.
- `status` loads the saved profile and validates it through the current-user endpoint.
- `incident` and `case` (UniBe cases) share one implementation and retrieve tickets through ServiceNow APIs and renders lists, details, Markdown descriptions, activity timelines, and images. `assignment-group` and `assigned-to [--me]` change assignments through pickers fed by the portal form's evaluated reference qualifiers, always confirming before a minimal PATCH (group changes include a required, overridable work note). `categorize` picks the service (`business_service`, operational `cmdb_ci_service_business`), then its operational offerings (`service_offering` with `parent=<service>`), then the assignment group (current value preselected; the form's own value is kept selectable), and sends all changes plus a required work note in one PATCH, warning if ServiceNow stored different values (the portal's client script resets the group when the offering changes; the API does not run it). `work-note` (internal `work_notes`), `reply` (customer-visible `comments`), and `resolve` (state Resolved plus the resolution code from the portal form's choices — `close_code` for incidents, `resolution_code` for cases — and `close_notes`) also preview and confirm before a minimal PATCH. All free text (including the group-change and categorize work notes) is written in `$VISUAL`/`$EDITOR`/`vi` through `editor.rs` like `git commit`: `#` lines are stripped, empty text aborts, and `-m/--message` skips the editor but not the preview.

The main flow is `src/main.rs` -> `src/cli.rs` -> `src/commands/`. `commands/ticket.rs` coordinates presentation and user interaction for both `incident` and `case`; domain parsing and formatting are kept in `ticket.rs`, `activity.rs`, `description.rs`, `images.rs`, `assignment.rs`, `categorization.rs`, `journal.rs`, and `resolution.rs`. `client.rs` owns authenticated HTTP access (GET everywhere; PATCH only in `update_assignment`, `update_categorization`, `add_journal`, and `resolve` via `patch_record`), endpoint/query construction, response validation, credential isolation, and download limits. `credentials.rs` is the only keyring integration.

## Build, test, and lint

The project uses Cargo and provides a `devenv` environment (`devenv.nix`) with Chrome, ChromeDriver, Rust, and git hooks.

```sh
# Enter the reproducible development environment
devenv shell

# Build
cargo build

# Run all tests
cargo test

# Run one test by name or module path
cargo test parses_portal_stream_oldest_first_and_drops_hidden_changes
cargo test commands::ticket::tests::plain_description_is_markdown_without_ansi

# Check formatting; apply formatting with `cargo fmt`
cargo fmt -- --check

# Run lint checks with warnings treated as errors
cargo clippy --all-targets --all-features -- -D warnings
```

Tests are predominantly module-local unit tests. HTTP behavior is tested with `mockito`; do not require a live portal for normal test runs. A useful CLI smoke check is `cargo run -- --help`.

## Repository conventions

- Propagate operational failures with `anyhow::Result`, `Context`, and `bail!`; preserve actionable error messages instead of silently converting errors to success.
- Keep ServiceNow-specific JSON tolerance in deserializers: nullable text becomes an empty `String`, reference fields accept either `display_value` or `value`, and malformed/empty references become `None`.
- Keep every table-specific difference (table name, wording, CLI name, resolution code field, caller field) in `TicketKind` (`ticket.rs`); never duplicate command, client, or parsing code per table.
- Validate user-controlled ticket numbers and ServiceNow `sys_id` values before using them in queries or paths. Keep download size capped and reject non-image content.
- Preserve credential boundaries: authenticated requests use the portal origin; arbitrary external image URLs must use the anonymous client.
- Keep presentation behavior in `commands/ticket.rs`: terminal output is styled only when attached to a terminal, JSON output is structured and omits optional fields when unused, and image/activity loading may fall back with an explicit warning.
- Maintain image ordering: description images come first, followed by image attachments not already referenced inline. Image markers are 1-based and must match the displayed image list.
- Activity streams are normalized to oldest-first order. If the portal stream is unavailable, fall back to `comments_and_work_notes` and warn the user.
- Avoid exposing secrets in diagnostics: `LoginProfile` redacts token and cookie values in `Debug`, and saved credentials belong in the system keychain rather than repository files.
- Use the existing `devenv.nix` git-hook configuration when changing code; it enables trailing-whitespace, large-file, JSON/YAML/TOML, shell shebang, Clippy, and rustfmt checks.
- Never probe a live ServiceNow endpoint with a command that can alter backend data. Live probing is restricted to safe `GET` requests; use mocked HTTP tests for all other behavior.
