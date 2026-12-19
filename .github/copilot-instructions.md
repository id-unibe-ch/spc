# Copilot instructions

## Project overview

`spc` is an asynchronous Rust CLI for the University of Bern ServiceNow portal. The binary is organized around these user-facing command groups:

- `login` opens a native Wry webview (WebKitGTK on Linux, WKWebView on macOS), waits for the portal's `window.g_ck` token and `glide_user_activity` cookie, then stores them in the system keychain. `--manual` (implied by `--token`/`--cookie`) skips the webview for users signing in elsewhere (e.g. with passkeys, which the webview does not support): missing values are asked with hidden prompts, pasted input is normalized (`normalize_credential`), and the values are validated through the current-user endpoint before saving.
- `status` loads the saved profile and validates it through the current-user endpoint, then shows a full-width "Needs Attention" section (replies from `client.reply_pending`, one request per reply-capable kind, plus new/updated rows of the other lists) above personal and group lists for incidents, UniBe cases, incident tasks, changes, and change tasks.
- `incident` and `case` (UniBe cases) share one implementation and retrieve tickets through ServiceNow APIs and renders lists, details, Markdown descriptions, activity timelines, and images. `assignment-group` and `assigned-to [--me]` change assignments through pickers fed by the portal form's evaluated reference qualifiers, always confirming before a minimal PATCH (group changes include a required, overridable work note). `categorize` picks the service (`business_service`, operational `cmdb_ci_service_business`), then its operational offerings (`service_offering` with `parent=<service>`), then the assignment group (current value preselected; the form's own value is kept selectable), and sends all changes plus a required work note in one PATCH, warning if ServiceNow stored different values (the portal's client script resets the group when the offering changes; the API does not run it). `work-note` (internal `work_notes`), `reply` (customer-visible `comments`), and `resolve` (state Resolved plus the resolution code from the portal form's choices — `close_code` for incidents, `resolution_code` for cases — and `close_notes`) also preview and confirm before a minimal PATCH. All free text (including the group-change and categorize work notes) is written in `$VISUAL`/`$EDITOR`/`vi` through `editor.rs` like `git commit`: `#` lines are stripped, empty text aborts, and `-m/--message` skips the editor but not the preview.
- `task` (`TicketKind::IncidentTask`, table `incident_task`, `TASK…`) reuses the same implementation but only offers `list`, `show`, `work-note`, `assignment-group`, `assigned-to`, and `resolve` (`TaskAction`); capabilities come from `TicketKind::supports_*`. Tasks have no resolution code: `ResolutionStyle::CloseState` picks the closing state (3 Closed Complete, 4 Incomplete, 7 Skipped) plus `close_notes`. Tasks link to their incident through `incident`; UniBe cases link 1:1 to an incident through their own `incident` field (the incident has no back-reference, and the portal shows neither link). `show` loads these links (`actions::load_related`: tasks and case by `<field>=<incident sys_id>`, the parent incident by the reference's sys_id) into a "Related" section/`related` JSON object. `incident create-task` creates a task (short description, description, required group, optional assignee of that group; `incident=<sys_id>` added via `CreateRequest::link`); `case create-incident` runs the incident create flow prefilled from the case (`Prefill::from_case`), then PATCHes the case's `incident` (`link_incident`), warning with both numbers if that fails. `assignment::literal_qualifier` unwraps unevaluated `javascript:'<query>'` qualifiers (task forms).
- `change-task` (`TicketKind::ChangeTask`, table `change_task`, `CTASK…`) uses the same `TaskCommand`/`TaskAction` as `task` (`TaskCommand::run(kind)`). Task-parent relations live in `TicketKind::parent()` (`IncidentTask`→`incident`, `ChangeTask`→`change_request`) and `task_kind()`; `client.tasks_of` loads a parent's tasks and `actions::create_task(client, parent, …)` creates and links them. Change tasks resolve with `ResolutionStyle::Code { field: "close_code", state: "3" }` (Closed; close codes successful/successful_issues/unsuccessful), and `TicketKind::final_states` marks Canceled (4) as final because the form has no `close_states` attribute. `change create-task` also asks for `change_task_type` (`CreateField::ChangeTaskType`, `--type`). `show` adds type, planned start/end, hold reason, close code (`ChangeTaskDetails`), and close notes; a change lists its change tasks and a change task its change under "Related".
- `change` (`TicketKind::Change`, table `change_request`, `CHG…`) shares `list`, `show`, `work-note`, `assignment-group`, and `assigned-to` and adds change-only actions (`ChangeAction`; `change.rs` holds the process logic): `create` (type Normal/Emergency/Standard without template, short description, description, competence center, configuration item searched among operational `cmdb_ci`, assignment group, planned start/end; impact/urgency/risk use form defaults; POSTed to `/api/sn_chg_rest/v1/change` with the description as `u_description_html`), `transition` (reads `/api/sn_chg_rest/change/{sys_id}/nextstates`, offers available states and lists blocked ones with unmet conditions; closing asks for `close_code` (form choices) and `close_notes`, PATCHes them, re-checks, then transitions; the transition PATCHes `{state: <label lowercased>}` to `/api/sn_chg_rest/change/{sys_id}` and reads the state back), `start`/`finish` (`work_start`/`work_end`, default now), `plan` (justification, implementation, risk, backout, test plan in the editor), and `schedule` (`start_date`/`end_date`). Times are entered as local `YYYY-MM-DD HH:MM[:SS]` or `now` and sent as UTC (jiff). Changes have no reply, images, categorize, or resolve (`supports_*`). A change links to its incident through `u_incident_chg`; a case links to its change through `change`. `show` prints change metadata, plans, and the next states; `incident create-change`/`case create-change` (`actions::create_change_from`, `supports_create_change`) create a change prefilled from the record (`Prefill::from_ticket`) with `u_incident_chg` set in the POST (the incident itself, or the case's incident); an incident may have many changes and is never PATCHed (its read-only `rfc`/`caused_by` fields are not used), while a case links 1:1 afterwards through its `change` field (`link_change`).
- `incident list`/`case list` show active tickets by default (`--all` includes inactive). `--filter` takes a qualifier language (`list_filter.rs`: `assignee:`, `group:`, `state:`, `priority:`, `number:`, `short:`; `,` = OR, `-` negates, bare words = full-text search); `--assigned-to-me`/`--assigned-to-group` are shortcuts for `assignee:me`/`group:mine`. Terms become `query::Condition`s on the shared `ListQuery`; assignee/group names match by dot-walked display name, and the current user, their groups (`sys_user_grmember`), or state choices are fetched only when a term needs them. `--sort <column> --sort-direction asc|desc` sets the order.
- `create` (`creation.rs`) reads the new-record portal form (`sys_id=-1`) for labels, mandatory flags, defaults, and choices, then asks, in this order, for affected user (incidents also set `caller_id`), Channel (`contact_type`, choices from the form), short description, description, competence center (`u_competence_center`, operational `u_competence_center` rows), business service (operational `cmdb_ci_service` with `service_classification=Business Service` and the competence center's `u_domain`; all without a competence center), service offering (`parent=<service>`), and assignment group (form qualifier if it is a plain query). Changing the competence center clears service and offering (`CreateDraft::set`). The technical service is deliberately never asked or sent, although the incident form marks it mandatory. Options (`-s`, `-m`, `--channel`, `--group`, …) skip their prompt and match by value, sys_id, or label; other mandatory form fields are sent with their form default (e.g. impact/urgency) or refused. The record is always previewed and confirmed before one POST; Channel and competence center are also shown by `show`.
- Change TUI actions are available with `C` from an incident or case; change records also provide `t` transition, `S`/`F` actual start/finish, `p` plan, and `d` schedule.

- `ui` starts a ratatui TUI (`src/ui/`): ticket types | paged list (50 rows, next page fetched near the end) | detail pane. Filter (`f`) and sort (`s`) build a `ListQuery` (`query.rs`, per ticket type, in-memory only) encoded into the ServiceNow query; `/` adds `123TEXTQUERY321` full-text search. Ticket actions reuse the CLI flows on keys (`w`, `R`, `x`, `c`, `g`, `a`, `A`, `T` create task for an incident or change, `I` create incident from a case; unsupported actions for a kind only warn); the detail pane shows related records; images open in an overlay (`i`, `o` opens in the browser). The list's first column shows attention markers (`●` reply, `+` new, `•` updated), `u` jumps to the next marked row, and the filter's single-valued Attention row sets `ListQuery.attention`; loading a detail marks the ticket seen.
- Attention (`attention.rs`, issue #9) needs no per-ticket requests: list/detail requests use `sysparm_display_value=all` and `ticket::normalize_record` keeps display text but raw `state` (→ `state_value`), `sys_updated_on`, `sys_updated_by`, and `u_customer_reply_pending` in `Tracking`. Precedence: `Reply` (`u_customer_reply_pending`, only kinds with `supports_reply`) > `New` (raw state `1`) > `Updated` (local only: `seen.rs` store `spc/seen.json` in the XDG state dir, newer `sys_updated_on` than the seen entry or the store's baseline, updater not the current user or `system`). `u_last_action_from_caller` and `needs_attention` are unreliable; do not use them. `attention:reply|new` is a filter qualifier; `updated` cannot be filtered server-side. CLI `list` fetches the current user only when an `Updated` candidate exists; `show` marks the ticket seen.

The main flow is `src/main.rs` -> `src/cli.rs` -> `src/commands/`. `commands/ticket.rs` coordinates presentation and user interaction for `incident`, `case`, `task`/`change-task`, and `change` (`IncidentCommand`/`CaseCommand`/`TaskCommand`/`ChangeCommand` wrap the shared `TicketAction`); domain parsing and formatting are kept in `ticket.rs`, `activity.rs`, `description.rs`, `images.rs`, `assignment.rs`, `categorization.rs`, `journal.rs`, `resolution.rs`, `change.rs`, and `creation.rs`; `attention.rs` and `seen.rs` hold the attention logic and local seen store. `client.rs` owns authenticated HTTP access (GET everywhere; PATCH only in `update_assignment`, `update_categorization`, `add_journal`, `resolve`, `update_fields`, `link_incident`, and `link_change` via `patch_record`, plus `transition` via the change API; POST only in `create`), endpoint/query construction, response validation, credential isolation, and download limits. `credentials.rs` is the only keyring integration.

Action flows (assignment, categorize, journal, resolve, create, create task, create incident from case, create change from incident or case, change transition, work times, plans, schedule) live once in `actions.rs` behind the `Interaction` trait (pick, input, compose, confirm, info/warn). The CLI implements it with dialoguer/stdout; the TUI implements it with `ui::bridge::Bridge`, which sends `Prompt`s with oneshot replies to the event loop. In the TUI, `ui/app.rs` holds state and message handling (background loads send `Message`s; stale results are dropped by generation), `ui/render.rs` draws, `ui/filter.rs`/`ui/picker.rs` implement the dialogs, `ui/detail.rs` renders the `show` content to ratatui `Text`, and `ui/mod.rs` owns the terminal lifecycle and suspends it for `$EDITOR`.

## Build, test, and lint

The project uses Cargo and provides a `devenv` environment (`devenv.nix`) with WebKitGTK on Linux, Rust, and git hooks.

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

### Probing the live portal

To inspect real ServiceNow request/response shapes, use the dev-only example `examples/probe.rs` (not shipped in the binary) instead of curl. It loads the token and cookie saved by `spc login` from the keychain (sharing `src/credentials.rs`), sends exactly one `GET` with the same headers/cookie as `ServiceNowClient`, and refuses URLs outside the portal origin. The status line goes to stderr, the body to stdout (JSON pretty-printed); non-2xx exits with 1.

```sh
cargo run -q --example probe -- /api/now/table/incident -q sysparm_limit=1 -q sysparm_fields=number,state
cargo run -q --example probe -- /api/now/ui/user/current_user --include   # also print response headers
cargo run -q --example probe -- '/some/page.do?sys_id=…' --raw            # body verbatim
```

`-q KEY=VALUE` is repeatable and URL-encoded automatically. If it fails with "no saved login", ask the user to run `spc login`.

## CI, releases, and Nix

Only Linux (`x86_64`, `aarch64`) and macOS (`aarch64`) are supported.

- `.github/workflows/ci.yml` runs on pushes to `main` and pull requests: rustfmt and Clippy (`-D warnings`), `cargo test --locked` plus a release build on each supported platform (binaries uploaded as workflow artifacts), and `nix flake check`/`nix build` on Linux and macOS.
- `.github/workflows/release.yml` runs when a GitHub Release is published. The release tag (`vX.Y.Z`, semver) is the version source: the workflow writes it into `Cargo.toml`/`Cargo.lock` (`cargo update --workspace`) before testing and building, so the committed `Cargo.toml` version is not bumped by hand. It uploads `spc-<tag>-<target>.tar.gz` plus `.sha256` files to that release.
- `flake.nix` packages `spc` with `rustPlatform.buildRustPackage` from `Cargo.lock`; the Nix build also runs the tests (with `cacert` for the HTTP client and a widened PTY for comfy-table output) and links nixpkgs' `aws-lc` and Linux WebKitGTK; on Linux `wrapGAppsHook3` adds `glib-networking` (WebKitGTK's TLS backend) to the runtime environment. When Rust dependencies change, update `Cargo.lock`. The flake exposes `packages.<system>.default`, `apps`, `overlays.default`, `checks`, and `formatter` (`nixfmt`). Update inputs with `nix flake update`.

```sh
nix build            # result/bin/spc
nix run . -- --help
nix profile install github:<owner>/spc
```

On NixOS/home-manager, add the flake as an input and use `inputs.spc.packages.${pkgs.stdenv.hostPlatform.system}.default` or apply `inputs.spc.overlays.default` and use `pkgs.spc`.

## Repository conventions

- Propagate operational failures with `anyhow::Result`, `Context`, and `bail!`; preserve actionable error messages instead of silently converting errors to success.
- Keep ServiceNow-specific JSON tolerance in deserializers: nullable text becomes an empty `String`, reference fields accept either `display_value` or `value`, and malformed/empty references become `None`.
- Keep every table-specific difference (table name, wording, CLI name, resolution style, caller field, incident/change link fields, create fields and endpoint, detail fields, supported actions) in `TicketKind` (`ticket.rs`); never duplicate command, client, or parsing code per table.
- The Table API rejects many queries on `sys_user.roles`, so `roles=` clauses of assignee reference qualifiers are checked through `sys_user_has_role` (`split_user_qualifier` in `assignment.rs`); never send them to `sys_user`.
- Validate user-controlled ticket numbers and ServiceNow `sys_id` values before using them in queries or paths. Keep download size capped and reject non-image content.
- Preserve credential boundaries: authenticated requests use the portal origin; arbitrary external image URLs must use the anonymous client.
- Keep presentation behavior in `commands/ticket.rs`: terminal output is styled only when attached to a terminal, JSON output is structured and omits optional fields when unused, and image/activity loading may fall back with an explicit warning.
- Maintain image ordering: description images come first, followed by image attachments not already referenced inline. Image markers are 1-based and must match the displayed image list.
- Activity streams are normalized to oldest-first order. If the portal stream is unavailable, fall back to `comments_and_work_notes` and warn the user.
- Avoid exposing secrets in diagnostics: `LoginProfile` redacts token and cookie values in `Debug`, and saved credentials belong in the system keychain rather than repository files.
- Use the existing `devenv.nix` git-hook configuration when changing code; it enables trailing-whitespace, large-file, JSON/YAML/TOML, shell shebang, Clippy, and rustfmt checks.
- Never probe a live ServiceNow endpoint with a command that can alter backend data. Live probing is restricted to safe `GET` requests (use `cargo run --example probe`); use mocked HTTP tests for all other behavior.
