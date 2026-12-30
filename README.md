# ✨ The Service Portal, at your fingertips

> **Here comes the solution you’ve been waiting for.**
>
> Meet **spc**: a simpler way to keep up with University of Bern incidents, cases, changes, problems, and outages — right from your terminal.

Browse tickets, find the details that matter, and take action without hopping between screens. Prefer a visual workflow? Open the built-in terminal interface and work through your queue there.

**Highlights**

- Browse incidents, UniBe cases, changes, tasks, problems, and outages.
- Search, filter, and sort tickets; spot replies, new tickets, and updates.
- Take supported actions: assign tickets, add work notes or customer replies,
  categorize, and resolve.
- Create linked tickets and set calendar reminders.
- Get desktop notifications for important updates, including tickets you watch.
- Choose quick commands or the interactive terminal interface.

![spc in action](assets/spc.gif)

## Get started

### Requirements

On Linux, release archives need GTK3 and WebKitGTK 4.1 to open the sign-in
window; install your distribution's runtime packages (for example,
`libgtk-3-0`, `libwebkit2gtk-4.1-0`, and `glib-networking` on Ubuntu). macOS
provides its own webview. Windows uses the Microsoft Edge WebView2 Runtime;
install the Evergreen Runtime if it is missing. Chrome and ChromeDriver are
only needed if you choose the optional `--chrome` sign-in mode.

### Install with Nix

If you have [Nix](https://nixos.org/download/) installed, add `spc` to your user profile:

```sh
nix profile install github:id-unibe-ch/spc
```

Or try it without installing:

```sh
nix run github:id-unibe-ch/spc -- --help
```

The desktop GUI is a separate package:

```sh
nix profile install github:id-unibe-ch/spc#spc-gui
```

### Install with Homebrew

If you are on macOS (on silicon) and you have [Homebrew](https://brew.sh) installed, you
can install `spc` using `brew`:

```sh
brew install id-unibe-ch/tap/spc
```

### Install a release

Download the archive for your system from [GitHub Releases](https://github.com/id-unibe-ch/spc/releases):

| System | Release archive |
| --- | --- |
| Linux, Intel/AMD 64-bit | `spc-<version>-x86_64-unknown-linux-gnu.tar.gz` |
| Linux, ARM 64-bit | `spc-<version>-aarch64-unknown-linux-gnu.tar.gz` |
| macOS, Apple silicon | `spc-<version>-aarch64-apple-darwin.tar.gz` |
| Windows, Intel/AMD 64-bit | `spc-<version>-x86_64-pc-windows-msvc.zip` |

Extract the archive, then put `spc` (or `spc.exe` on Windows) somewhere on
your `PATH`, such as `/usr/local/bin` on Unix-like systems. The archive also
contains the desktop GUI `spc-gui` (`spc-gui.exe`) and the `gh-spc-issue`
GitHub CLI extension.

The GUI is also released as an installer:

| System | Installer |
| --- | --- |
| Linux (Debian, Ubuntu) | `spc-gui-<version>-<target>.deb` |
| Linux (any distribution) | `spc-gui-<version>-<target>.AppImage` |
| macOS, Apple silicon | `spc-gui-<version>-aarch64-apple-darwin.dmg` (not notarized: right-click → **Open** on first start) |
| Windows | `spc-gui-<version>-x86_64-pc-windows-msvc.msi` or `…-setup.exe` |

On Windows, `spc.exe` and `spc-gui.exe` are code-signed (see [Code signing policy](#code-signing-policy));
check the signature under **Properties → Digital Signatures**. Releases from
before signing may be flagged by Microsoft Defender as a false positive; report
it at the [Microsoft Security Intelligence portal](https://www.microsoft.com/wdsi/filesubmission)
and, after checking the `.sha256` file, unblock the download with
`Unblock-File .\spc.exe` in PowerShell.

## Your first steps

Sign in to your University of Bern ServiceNow portal. Replace the example URL with your portal address:

```sh
spc login https://your-service-portal.example
spc info
spc status
```

`spc info` checks your sign-in. `spc status` shows recent active tickets
assigned to you and your groups, with a **Needs Attention** section for
customer replies and other tickets that need a look. Refresh it every 30
seconds with `spc status --watch`, or choose an interval with
`spc status --watch 10`; press Ctrl-C to stop.

If the sign-in window does not work for you, try Chrome:

```sh
spc login --chrome https://your-service-portal.example
```

This option requires Chrome and ChromeDriver.

## Work your way

### Configuration

Settings are optional and live in `spc/config.toml` in your config directory
(`$XDG_CONFIG_HOME`, or `~/.config` by default). Add only the options you want
to change; these are all available settings:

```toml
[theme]
focused_border = "#f3a932"
unfocused_border = "dark_gray"
accent = "light_blue"
disabled = "dark_gray"
warning = "yellow"
error = "red"
selection_foreground = "white"
selection_background = "#303030"

[columns]
tickets = ["number", "type", "attention", "priority", "state", "requester", "assignment-group", "assigned-to", "short-description"]
outages = ["number", "attention", "type", "begin", "end", "configuration-item", "short-description"]

[debug]
http_log_file = "/path/to/spc-http.log"

[daemon]
transport = "auto"      # auto, amb (push updates), or poll
poll_interval = 60      # seconds between checks
kinds = ["incident", "case", "task", "change", "change-task", "problem", "outage"]

[daemon.notify]
reply = true            # a customer replied
resolved_reply = true   # a customer commented on a resolved ticket
assigned_to_me = true   # a ticket was assigned to you
new_in_group = true     # a new ticket arrived in one of your groups
updated = true          # someone else changed a ticket
watched = true          # a ticket you watch changed

[ui]
start_daemon = true     # start notifications while the TUI is open

[update]
check = true            # check for newer releases
```

Theme colors accept terminal color names or `#RRGGBB`. `http_log_file` is
optional and intended for troubleshooting. The daemon watches the listed ticket
types and sends the selected notifications; `poll_interval` controls its
periodic checks. Remove an option to use its default.

### List columns

The `[columns]` settings above choose the visible columns and their order across
CLI, TUI, GUI, `status`, and `queue`. `number` is always kept. `type` is shown
only in mixed lists and for outages.

**Requester** shows the incident's caller or the case's affected user, using the
external sender's email or name instead of **Extern** when available. Other
ticket types show who opened them. Optional raw columns are `caller`,
`opened-by` (display name), and `created-by` (ServiceNow username).

Override the configured columns for one CLI invocation:

```sh
spc incident list --columns number,requester,short-description
spc case list --columns number,opened-by,created-by,short-description
spc status --columns number,requester,short-description
spc queue --columns number,type,attention,requester,short-description
spc outage list --columns number,begin,end,short-description
```

`--format json` keeps all fields regardless of visible columns. Compact
`status` rows keep the number and description first, omit redundant assignments,
and show only extra columns that fit; `queue` keeps its number, type, attention,
and update time before the other selected columns.

In the TUI, press `V`: Space toggles a column, `J`/`K` moves it, `r` restores
defaults, Enter saves, and Esc cancels. In the GUI, click **Columns…**, press
`V`, or right-click a column header; use checkboxes and up/down buttons.
Both dialogs save to `config.toml` without replacing other settings or comments.
If the file is read-only, changes apply for the session and a warning is shown.

### TUI

```sh
spc ui
```

Use the arrow keys to move around. Press `?` for the in-app guide; press `q` to leave.

The source pane separates **Built-in** views from ServiceNow **My lists**. A
saved task list can show incidents, UniBe cases, incident tasks, changes, and
change tasks together. Press `f` to filter by ticket type; filters, search, and
sort refine the view without changing the saved list in ServiceNow.
My lists are sorted alphabetically and retain saved grouping. Records on other
tables are shown read-only, with filtering and sorting limited by table
permissions and available fields. Queries that cannot be safely refined are
reported as errors.

Press `u` to jump to the next ticket needing attention. Opening a ticket marks
it as seen; press `W` in its details to manage its watch lists.
Attachments are listed in the detail pane; press `D` to choose one and either
open it with the default application or download it.

In the details, `]`/`[` jump to the next/previous comment or work note,
`}`/`{` to the next/previous section, `v` switches between the conversation and
the full timeline, and `L` opens one of the ticket's links in the browser.

### Desktop GUI

```sh
spc-gui
```

`spc-gui` offers everything the TUI does in a desktop window: click ticket
types, the attention queue, or your ServiceNow lists in the sidebar; sort by
clicking column headers, resize columns and panes by dragging, and scroll the
list to load more tickets. Type a filter (the same qualifiers as
[Filter and sort lists](#filter-and-sort-lists)) or search text above the list.
The detail pane shows the rendered ticket with an outline, related records,
attachments (open or download), and image thumbnails that open in a viewer.
Actions are available as buttons, in the row context menu (right click), and
with the TUI's keys; press `?` for all shortcuts. Notes and replies are written
in a built-in Markdown editor with a live preview and the ticket context next
to it; `Ctrl+Enter` continues to the confirmation.

Sign in from the GUI's start screen with your portal URL (press Enter or click
the button); it uses the same keychain entry as `spc login`, so signing in once
is enough for both. If the portal window cannot sign you in (for example with a
passkey), use `spc login --manual` instead. Like `spc ui`, the GUI starts the
notification daemon unless `[ui] start_daemon = false` is set.

On Linux, the GUI needs the same WebKitGTK runtime as the sign-in window. If
the window stays blank (some Wayland/NVIDIA setups), start it with
`WEBKIT_DISABLE_DMABUF_RENDERER=1 spc-gui`.


### Use quick commands

```sh
spc incident list
spc incident show INC0012345
spc incident show INC0012345 --open
spc case list
spc case show UniBe0003963 --timeline
spc task list --assigned-to-group
spc task show TASK0012345
spc change list
spc change show CHG0012345 --timeline
spc change-task show CTASK0012345
spc problem list
spc problem show PRB0012345
spc outage list
spc outage show OUT0001072
```

Work through active tickets needing your attention across your assignments and
your groups:

```sh
spc queue          # list incidents, cases, tasks, changes, and change tasks
spc queue work     # keep choosing tickets, viewing details, and taking action
```

The queue orders tickets by their oldest update first, including customer
replies, new tickets, replies after resolution, and unseen updates. In
`queue work`, choose a ticket and use the menu to reply, add a work note,
resolve or transition, assign a person or group, or categorize when the ticket
supports it. Existing previews and confirmations still apply. Refresh or exit
from the menu; the session stays open after each action. Tickets leave the
queue when they no longer need attention: opening clears an unseen-update
marker, but a new ticket remains until its state changes. The TUI also has a
separate **Queue** list.

Add `--open` to `show` to open the ticket in your system browser without
printing its details.

`show` includes the conversation (comments, work notes, and attachments, oldest
first). Add `--timeline` for the full history with field changes and the emails
ServiceNow sent. Links are clickable in terminals that support it and are also
listed numbered after the details.

`show` also displays linked records when available: for example, an incident's
tasks, case, and changes, or a change's related incident and tasks.

Every record type supports listing, opening, and downloading ServiceNow
attachments:

```sh
spc incident attachments INC0012345
spc incident attachments INC0012345 --open 1
spc incident attachments INC0012345 --download 2
spc incident attachments INC0012345 --download 2 --output ./report.pdf
```

Downloads go to the system Downloads directory unless `--output` is given.
Existing files are never overwritten.

### See what needs you

Lists, `show`, `spc status`, and the TUI mark tickets that need your attention,
most important first:

| Marker | TUI | Meaning |
| --- | --- | --- |
| `Reply` | `●` | The customer answered and no agent has replied since (incidents and cases) |
| `New` | `+` | The ticket is still in its initial state (New, or Open for tasks) |
| `Resolved reply` | `○` | The customer commented on a resolved ticket (often thanks; reopen or reply if it is not fixed) |
| `Updated` | `•` | Someone else changed the ticket since you last opened it |

ServiceNow keeps a customer reply pending until an agent comments, also after
resolving, so a resolved ticket shows `Resolved reply` until it closes or
someone comments. Comments on tickets where you are the customer (caller or
affected user) are never replies. `Updated` is tracked on this computer;
opening a ticket with `show` or in the TUI marks it as seen. Use
`attention:reply`, `attention:resolved-reply`, or `attention:new` in a list
filter to find those types of tickets.

### Get desktop notifications

```sh
spc daemon                       # stays in the foreground; stop with Ctrl+C
spc daemon --test-notification   # check that notifications appear
```

The daemon watches the active tickets assigned to you or your groups and shows a
desktop notification when a customer replies, a ticket is assigned to you, a new
ticket arrives in one of your groups, or someone else updates a ticket.
Tickets that list you as a watcher are included too. The first load is quiet;
notifications report changes that happen after the daemon starts.

To run it in the background without the TUI,
use a systemd user unit on Linux (`~/.config/systemd/user/spc-daemon.service`,
then `systemctl --user enable --now spc-daemon`):

```ini
[Unit]
Description=spc ticket notifications
After=graphical-session.target

[Service]
ExecStart=%h/.nix-profile/bin/spc daemon
Restart=on-failure
RestartSec=300

[Install]
WantedBy=default.target
```

On macOS, use a launchd agent (`~/Library/LaunchAgents/ch.unibe.spc.daemon.plist`,
then `launchctl load ~/Library/LaunchAgents/ch.unibe.spc.daemon.plist`):

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>ch.unibe.spc.daemon</string>
  <key>ProgramArguments</key>
  <array><string>/usr/local/bin/spc</string><string>daemon</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
</dict>
</plist>
```

Adjust the path to `spc` to your installation.

### Filter and sort lists

`list` shows active tickets, newest first. Add `--all` to include resolved, closed, and canceled tickets. Filter with `-f`/`--filter`, which you can repeat; terms are combined with AND:

```sh
spc incident list --assigned-to-me
spc incident list --assigned-to-group --sort priority --sort-direction asc
spc incident list -f 'assignee:me state:new,"in progress"'
spc case list -f 'group:"Service Desk" -priority:4,5 printer' --all
spc incident list -s "vpn timeout"
```

| Qualifier | Matches |
| --- | --- |
| `assignee:<name>` / `me` / `none` | Assignee name or user name contains the value; `me` is you; `none` means unassigned |
| `group:<name>` / `mine` / `none` | Assignment group name contains the value; `mine` means any of your groups |
| `state:<label or code>` | State, for example `new`, `"in progress"`, or `2` |
| `priority:<1-5>` | Priority |
| `number:<prefix>` | Ticket number starts with the value |
| `short:<text>` | Short description contains the value |
| `attention:reply` / `resolved-reply` / `new` | Customer reply awaits an answer / customer commented on a resolved ticket / ticket is still new (`updated` cannot be filtered) |

- Commas separate alternatives (OR).
- Put `-` before a qualifier to exclude matches.
- Quote values that contain spaces, commas, or colons; quoted `"me"`, `"mine"`, and `"none"` are treated as plain names.
- Words without a qualifier, and `-s`/`--search`, become a full-text search.
- `--assigned-to-me` is the same as `assignee:me`; `--assigned-to-group` is the same as `group:mine`.
- `--sort` accepts `number`, `short-description`, `state`, `priority`, `assignment-group`, or `assigned-to`; `--sort-direction` accepts `asc` or `desc`.

Get JSON output when you need it for another tool:

```sh
spc incident list --format json
```

### Take action

`incident` and `case` offer the same set of actions. For example:

```sh
spc incident assignment-group INC0012345
spc incident assigned-to INC0012345 --me
spc incident categorize INC0012345
spc incident work-note INC0012345
spc incident reply INC0012345
spc incident resolve INC0012345
spc incident remind-me INC0012345
```

Before an update is sent, `spc` shows you a preview and asks you to confirm.
Work notes are internal; replies are visible to the customer. For notes and
replies, your editor opens so you can write comfortably (`$VISUAL`, then
`$EDITOR`, otherwise `vi`, or Notepad on Windows).

`remind-me` asks when to remind you (local time), adds a work note, creates a
calendar event, and opens it in your calendar app. Supply `--at` to skip the
time prompt:

```sh
spc incident remind-me INC0012345 --at "2026-12-23 10:30"
spc case remind-me UniBe0003963
spc change remind-me CHG0012345
```

The `.ics` event is 30 minutes long with an alert at its start. If your
calendar app cannot open it, `spc` tells you where to find the file.

### Develop a GitHub issue from a ticket

With Home Manager and the `spc` flake as an input, install the extension with:

```nix
programs.gh = {
  enable = true;
  extensions = [
    inputs.spc.packages.${pkgs.stdenv.hostPlatform.system}.gh-spc-issue
  ];
};
```

The extension uses its matching `spc` automatically. With the flake overlay,
use `pkgs.gh-spc-issue` instead. Install `spc` separately to run `spc login`.

Alternatively, install the extension from the extracted release archive,
keeping its directory in place afterwards:

```sh
cd gh-spc-issue
gh extension install .
```

Install `spc` on `PATH`, sign in with `spc login`, and authenticate with
`gh auth login`. On Windows, local script extensions also need Git for
Windows. From the target GitHub repository, run:

```sh
gh spc-issue develop INC0012345
gh spc-issue develop INC0012345 -c
```

The editor shows ticket context in frontmatter, which is stripped before
publication. The editable title and issue body are published; review them
carefully. After issue creation, confirm the backlink work note; then
`gh issue develop` creates a linked branch. `-c` also checks it out.
Incidents, cases, incident tasks, changes, and change tasks are supported.
If a later step fails, the command prints the issue URL and recovery
instructions; do not rerun it to create another issue.

### Watch lists

Add or remove people with `watch` and `unwatch` to watch lists:

```sh
spc incident watch INC0012345 --me                     # asks which list
spc incident watch INC0012345 --user "Muster" --list both
spc case unwatch UniBe0003963 --me --list work-notes
```

`--list` takes `watch`, `work-notes`, or `both`. Without `--user` or `--me`,
`watch` searches for a user and `unwatch` lets you pick a current member.
Only lists the portal lets you edit can be changed: both on incidents, cases,
and changes; only the work notes list on change tasks. Incident tasks and
problems show their lists read-only; outages have none.

### Service navigation

`categorize` and `create` ask for the service and its offering in one list of
`Service › Offering` entries; type part of either name to narrow it down, so
you do not need to know which service an offering belongs to. `--offering` on
`create` works the same way: without `--service`, the offering's service is
chosen too (add `--service` if the offering name exists in several services).

### Assignment group routing

ServiceNow assigns incidents and cases to a group based on their service. When
you `categorize` or `create` one, pick **Automatic (from service)** (the default
when the service changes) to accept that group. If you pick a group yourself,
`spc` moves the ticket back to it when ServiceNow routes it elsewhere, adding an
automatic work note. ServiceNow may still email the group it routed to.

Incident tasks (`TASK…`) are assigned parts of incidents and support listing,
viewing, work notes, assignment changes, and resolution. Change tasks
(`CTASK…`) offer similar actions for changes. Problems (`PRB…`) and outages
(`OUT…`) can only be listed and viewed; they cannot be changed in `spc`.
Outages that have ended are hidden unless you use `--all`.

### Portal build check

ServiceNow does not tell regular users which release it runs, so `spc` reads
the build date the portal embeds in its login page on every run. Only builds
`spc` was tested against accept changes; on any other build
`spc` warns, keeps reading, and refuses every create and update. `spc info`
and `spc status` show the build.

If you are sure the new build behaves the
same, allow changes once with `--ignore-version`:

```sh
spc --ignore-version incident work-note INC0012345
```

### Update check

`spc` asks GitHub at most once a day for the latest
[release](https://github.com/id-unibe-ch/spc/releases) (cached in
`$XDG_STATE_HOME/spc/update.json`) and, when a newer one exists, warns on
stderr after the command (only in a terminal), in the TUI's status bar, and
with one desktop notification from `spc daemon`. A failed check is silent.
Turn it off in `spc/config.toml`:

```toml
[update]
check = false
```

### Work on changes

Change requests (`CHG…`) follow a process (New → Assess → Authorize →
Scheduled → Implement → Review → Closed). `spc change` offers `list`, `show`,
`work-note`, `assignment-group`, and `assigned-to` like the other types, plus:

```sh
spc change create --type normal -s "Replace core switch" --ci "Switch" --start "2026-12-23 08:00" --end "2026-12-23 10:00"
spc change transition CHG0012345            # pick the next state
spc change transition CHG0012345 closed --close-code successful -m "Done"
spc change start CHG0012345                 # actual start, default now
spc change finish CHG0012345 --at "2026-12-23 09:45"
spc change plan CHG0012345                  # edit all five plans in one editor
spc change plan CHG0012345 implementation   # edit only the implementation plan
spc change schedule CHG0012345 --start "2026-12-24 08:00" --end "2026-12-24 09:00"
spc incident create-change INC0012345
spc case create-change UniBe0003963
spc change create-task CHG0012345 --type implementation --group "Network"
```

`show` lists the change details, its plans, and the states it can move to
next; states that are blocked show what is missing. Closing asks for a close
code and close notes. Times are local (`YYYY-MM-DD HH:MM`, or `now`). Changes
have no replies, images, categorization, or resolve. `incident create-change`
and `case create-change` create a change prefilled from the incident or case.
The change is linked to the incident (for a case, to the case's incident); an
incident can have several changes. A case is also linked to its change (one
change per case).

The combined plan editor starts with the existing justification,
implementation, risk and impact, backout, and test plans. Write under each
`## <plan>` heading without changing or reordering these headings (other
headings are kept); an empty section clears that plan. Saving previews the changes and asks for confirmation before
updating the changed fields together. `-m` requires a named plan.

In `spc ui`, press `t` to transition a change, `S`/`F` to record the actual
start/finish, `p` to edit all five plans together, `d` to set the schedule,
and `C` on an incident or case to create a change for it, or `T` on a change
to create a change task.

### Create a ticket

```sh
spc incident create
spc case create -s "Printer jams" --channel phone --group "Service Desk"
```

```sh
spc incident create-task INC0012345 --group "Network"
spc case create-incident UniBe0003963
```

`create-task` asks for a short description, description, assignment group, and
optionally an assignee of that group, then creates the task under the incident.
`spc change create-task` works the same for changes and also asks for the task
type (planning, implementation, testing, or review; `--type`).
`create-incident` runs the normal incident creation with every prompt
prefilled from the case, then links the case to the new incident (one incident
per case). If linking fails, `spc` warns and names both records so you can link
them in ServiceNow.

`create` asks for everything the new-record form needs: affected user, channel (how the user contacted the service desk), short description, description (write Markdown in your editor; it is saved as HTML for incidents and cases), competence center, business service and service offering (picked together from one `Service › Offering` list; only services of the competence center's domain, all if no competence center is chosen), and assignment group. Any value given as an option skips its prompt; the record is always previewed before it is created.

In `spc ui`, press `n` to fill in the same fields in a form; submitting shows the preview, and only `y` creates the ticket. Press `T` on an incident or change to create a task, or `I` on a case to create its incident.


### Help

To see all options for any command, add `--help`:

```sh
spc --help
spc incident --help
spc case --help
spc task --help
spc change --help
spc change-task --help
spc problem --help
spc outage --help
```

## Development Environment

Run `devenv shell` for Rust, Node.js (GUI syntax checks), git hooks, and
WebKitGTK on Linux. The GUI has no frontend build step.

```sh
devenv shell -- cargo test --locked
devenv shell -- sh -c 'for f in crates/spc-gui/ui/js/*.js; do node --check "$f" || exit 1; done'
```

## Made with AI

**spc is an AI-created solution**, built to make everyday ServiceNow work feel a little less like work.

## Code signing policy

Windows release binaries (`spc.exe`, `spc-gui.exe`) are signed; the GUI
installers contain the signed `spc-gui.exe`. Free code signing is provided by
[SignPath.io](https://about.signpath.io), certificate by
[SignPath Foundation](https://signpath.org).

- Committers and reviewers: members of the
  [id-unibe-ch](https://github.com/id-unibe-ch) organization with write access
  to this repository; changes reach `main` only through reviewed pull requests.
- Approvers: [@kreemer](https://github.com/kreemer).

Only binaries built by this repository's GitHub Actions release workflow from
its own source code are signed.

### Privacy

spc does not collect telemetry. It only sends data to the ServiceNow portal you
sign in to, loads images that ticket descriptions link to (without
credentials), and, unless disabled (see [Update check](#update-check)), asks
the GitHub API for the latest release. Credentials stay in your system keychain.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in spc by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
