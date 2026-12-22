# ✨ The Service Portal, at your fingertips

> **Here comes the solution you’ve been waiting for.**
>
> Meet **spc**: a simpler way to keep up with University of Bern incidents, cases, changes, problems, and outages — right from your terminal.

Browse tickets, find the details that matter, and take action without hopping between screens. Prefer a visual workflow? Open the built-in terminal interface and work through your queue there.

## Get started

### Install with Nix

If you have [Nix](https://nixos.org/download/) installed, add `spc` to your user profile:

```sh
nix profile install github:id-unibe-ch/spc
```

`spc login` uses a native webview: GTK3 and WebKitGTK 4.1 on Linux, and
WKWebView on macOS. Nix supplies the Linux webview libraries; no browser or
driver is needed for the default login.

For special cases where the native window cannot complete sign-in, opt in to
Chrome with `spc login --chrome https://your-service-portal.example`. This mode
requires Google Chrome and a compatible `chromedriver` on your `PATH`; set
`SPC_CHROME_BINARY` if Chrome is installed at a nonstandard location.

Or try it without installing:

```sh
nix run github:id-unibe-ch/spc -- --help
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

Extract the archive, then put the `spc` program somewhere on your `PATH`, such as `/usr/local/bin`.

## Requirements for release archives

Standalone Linux release archives dynamically link against **GTK3** and
**WebKitGTK 4.1**. Install your distribution's GTK3 and WebKitGTK 4.1 runtime
packages (for example, `libgtk-3-0` and `libwebkit2gtk-4.1-0` on Ubuntu 22.04)
plus `glib-networking`, which WebKitGTK needs to load HTTPS pages, and run
`spc login` in a graphical desktop session. Chrome and ChromeDriver are only
needed if you use the optional `--chrome` login mode; install both and make
`chromedriver` available on your `PATH`. On macOS, WKWebView is provided by the
operating system; no additional browser or driver is needed for the default
login.

To build from source on Linux, install the GTK3 and WebKitGTK 4.1 development
packages (on Ubuntu: `libgtk-3-dev` and `libwebkit2gtk-4.1-dev`) and
`pkg-config`. On macOS, build with the Apple SDK, which provides the WebKit
framework.

## Your first steps

Sign in to your University of Bern ServiceNow portal. Replace the example URL with your portal address:

```sh
spc login https://your-service-portal.example
spc info
spc status
```

The sign-in opens a native webview window. Once you finish signing in, `spc` saves your session securely in your system keychain.

Passkeys do not work in that window. You can instead sign in with your
normal browser and copy the session into `spc`:

1. Sign in to the portal in your browser.
2. Open the developer tools console on a portal page, enter `g_ck`, and copy the result (the token).
3. Under Storage (Firefox) or Application → Cookies (Chrome, Safari), copy the
   value of the `glide_user_activity` cookie for the portal.
4. Run `spc login --manual https://your-service-portal.example` and paste both
   values at the hidden prompts.

`--token <G_CK>` and `--cookie <VALUE>` pass the values directly and imply
`--manual`, but they stay in your shell history. `spc` checks the values with
the portal before saving them.

`spc info` checks the saved login. `spc status` shows your 20 newest active
incidents, UniBe cases, incident tasks, changes, and change tasks assigned directly to you, plus 20 per
type assigned to your groups (without repeating your own tickets). A **Needs
Attention** section on top collects the tickets that need you (see
[See what needs you](#see-what-needs-you)), including every incident and case of
yours or your groups with an unanswered customer reply. Sections appear side by
side where the terminal is wide enough. Refresh the dashboard every 30 seconds
with `spc status --watch`, or choose an interval with `spc status --watch 10`.
Watch mode shows the local time of the last successful refresh. Press Ctrl-C
to stop watching.

## Work your way

### Browse in the terminal

```sh
spc ui
```

Use the arrow keys to move around. Press `?` for the in-app guide; press `q` to leave.

The TUI optionally reads `spc/config.toml` from the XDG config directory
(`$XDG_CONFIG_HOME`, or `~/.config` by default). No file is needed; the built-in
colors are used when it is absent. For example:

```toml
[theme]
focused_border = "#f3a932"
accent = "light_blue"
selection_background = "#303030"
```

Theme colors accept terminal color names or `#RRGGBB`. Available roles are
`focused_border`, `unfocused_border`, `accent`, `disabled`, `warning`, `error`,
`selection_foreground`, and `selection_background`. Invalid settings produce a
warning and leave the built-in theme in use.

For HTTP troubleshooting in either the CLI or TUI, optionally add a log file
path to the same config:

```toml
[debug]
http_log_file = "/path/to/spc-http.log"
```

Requests append their method and path, followed by the response status or a
transport-error marker. Query values, headers, cookies, credentials, request and
response bodies, and ticket text are never logged; record IDs in paths are
redacted. New log files are private on Unix. Remove the setting to disable
logging. If the file cannot be opened, spc warns and continues without logging.
Review logs before sharing them.

The source pane separates **Built-in** views from ServiceNow **My lists**. A saved task list shows incidents, UniBe cases, incident tasks, changes, and change tasks together, with a type beside each ticket; other task types are excluded. Press `f` to filter a mixed list by ticket type (All, Incidents, UniBe cases, Incident tasks, Changes, or Change tasks). State filtering is available after choosing one type. Outages are a separate built-in view; saved lists for `cmdb_ci_outage` are supported individually, not as task-list types. Other-table lists are shown but unavailable. Filters, search, and sort refine a saved list without changing it in ServiceNow. Saved grouping appears as a flat list with a notice; OR/NQ conditions show an error rather than unrestricted results.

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

Add `--open` to `show` to open the ticket in your system browser without
printing its details.

`show` lists related records: an incident shows its incident tasks and the
UniBe case and changes linked to it; a case shows its incident and change; a
task shows its incident; a change shows its incident, case, and change tasks; a
change task shows its change. The web portal does not show these links.

### See what needs you

Lists, `show`, `spc status`, and the TUI mark tickets that need your attention,
most important first:

| Marker | TUI | Meaning |
| --- | --- | --- |
| `Reply` | `●` | The customer answered and no agent has replied since (incidents and cases) |
| `New` | `+` | The ticket is still in its initial state (New, or Open for tasks) |
| `Updated` | `•` | Someone else changed the ticket since you last opened it |

`reply` and `new` come from ServiceNow (`u_customer_reply_pending` and the
state), so they need no extra requests and can be filtered with
`-f attention:reply,new` or the TUI filter's **Attention** row. `updated` is
tracked on this computer: opening a ticket with `show` or in the TUI detail pane
marks it as seen in `spc/seen.json` in your state directory
(`$XDG_STATE_HOME`, or `~/.local/state` by default). Changes by you or by
ServiceNow background jobs (`system`) are ignored, tickets you never opened only
count as updated when they changed after `spc` first created that file, and
entries are forgotten after 180 days. In the TUI, press `u` to jump to the next
ticket that needs attention.

### Get desktop notifications

```sh
spc daemon                       # stays in the foreground; stop with Ctrl+C
spc daemon --test-notification   # check that notifications appear
```

The daemon watches the active tickets assigned to you or your groups and shows a
desktop notification when a customer replies, a ticket is assigned to you, a new
ticket arrives in one of your groups, or someone else updates a ticket. Tickets
listing you as a watcher or work notes watcher (by user, not by e-mail address)
are watched too: any change by someone else, including adding you, is reported. It
listens on ServiceNow's message bus (the push channel the portal uses), so
changes arrive within seconds; while the bus is unavailable it polls instead.
Starting the daemon is silent: only changes after the start are reported. When
the login expires it shows a notification and exits; run `spc login` and start
it again.
Outages are monitored separately from assigned tickets; current and open-ended
outages produce update notifications.

Settings live in the `[daemon]` section of `spc/config.toml` (all optional):

```toml
[daemon]
transport = "auto"      # auto (message bus, polling as fallback) | amb | poll
poll_interval = 60      # seconds between polls when not using the message bus
kinds = ["incident", "case", "task", "change", "change-task", "problem", "outage"]

[daemon.notify]
reply = true            # customer replied
assigned_to_me = true   # someone assigned a ticket to you
new_in_group = true     # new ticket in one of your groups
updated = true          # someone else changed a ticket
watched = true          # someone else changed a ticket you watch (false: ignore watched tickets)
```

`--transport` and `--interval` override the file.

Only one daemon runs at a time: it holds a lock on `spc/daemon.lock` in the state
directory, and a second `spc daemon` exits with "already running". `spc ui`
starts the daemon along and stops it again when the TUI exits; its output goes to
`spc/daemon.log` in the state directory. If a daemon is already running (started
manually or by another `spc ui`), the TUI leaves it alone and checks every minute
whether it has to take over. A daemon that stops with an error is reported in the
TUI's status bar. Disable this with:

```toml
[ui]
start_daemon = false
```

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
| `attention:reply` / `new` | Customer reply awaits an answer / ticket is still new (`updated` cannot be filtered) |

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
```

Before an update is sent, `spc` shows you a preview and asks you to confirm. Work notes are internal; replies are visible to the customer. For notes and replies, your editor opens so you can write comfortably. The top of the file shows the ticket (state, priority, caller, assignee, group, description) and its conversation, newest first, between two `---` lines; that block is removed before sending, so everything you write below it, including `#` headings, is kept.

#### Watch lists

People on a ticket's **watch list** get mail about replies; people on its
**work notes list** also get mail about work notes. `show` (and the TUI detail
pane, key `W`) lists both. Add or remove people with `watch` and `unwatch`:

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

`categorize` and `create` ask for the service and its offering in one list of
`Service › Offering` entries; type part of either name to narrow it down, so
you do not need to know which service an offering belongs to. `--offering` on
`create` works the same way: without `--service`, the offering's service is
chosen too (add `--service` if the offering name exists in several services).

ServiceNow assigns incidents and cases to a group based on their service. When
you `categorize` or `create` one, pick **Automatic (from service)** (the default
when the service changes) to accept that group. If you pick a group yourself,
`spc` moves the ticket back to it when ServiceNow routes it elsewhere, adding an
automatic work note. ServiceNow may still email the group it routed to.

Incident tasks (`TASK…`) hand part of an incident to another group. `spc task`
offers `list`, `show`, `work-note`, `assignment-group`, `assigned-to`, and
`resolve`; resolving a task asks for a closing state (Closed Complete,
Incomplete, or Skipped) and close notes.

Change tasks (`CTASK…`) do the same for a change: `spc change-task` offers the
same actions. Resolving a change task sets it to Closed with a close code
(Successful, Successful with issues, or Unsuccessful) and close notes; canceled
tasks cannot be closed. `show` adds the task type, planned start and end, hold
reason, close code, and close notes.

Problems (`PRB…`) are read-only: `spc problem` offers only `list`, `show`, and
`images`, and the TUI refuses every action on them, because a wrong update
sends a lot of mail. `show` adds the configuration item, known error,
resolution code, cause notes, workaround, fix notes, and close notes; an
incident lists its problem and a problem its incidents under "Related".

Outages (`OUT…`, table `cmdb_ci_outage`) are read-only too: `spc outage` offers
only `list`, `show`, and `images`. The default list includes outages whose end
time is in the future or unset; `--all` includes ended outages. `show` includes
the outage type, affected configuration item, begin/end times, duration,
details, and message. Outages appear in the TUI and can be watched by the
daemon, but are not part of `spc status`.

#### Portal build check

ServiceNow does not tell regular users which release it runs, so `spc` reads
the build date the portal embeds in its login page (`g_builddate`) on every
run. Only builds `spc` was tested against accept changes; on any other build
`spc` warns, keeps reading, and refuses every create and update. `spc info`
and `spc status` show the build. If you are sure the new build behaves the
same, allow changes once with `--ignore-version`:

```sh
spc --ignore-version incident work-note INC0012345
```

To see the build yourself, open the portal's `/login.do` page source and
search for `g_builddate`. The REST APIs `spc` uses are pinned to fixed versions
(`/api/now/v2/table`, `/api/now/v1/attachment`, `/api/sn_chg_rest/v1/change`).

#### Update check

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

`create` asks for everything the new-record form needs: affected user, channel (how the user contacted the service desk), short description, description (write Markdown in your editor; it is saved as HTML for incidents and cases), competence center, business service and service offering (picked together from one `Service › Offering` list; only services of the competence center's domain, all if no competence center is chosen), and assignment group. Any value given as an option skips its prompt; the record is always previewed before it is created. In `spc ui`, press `n` to fill in the same fields in a form; submitting shows the preview, and only `y` creates the ticket. Press `T` on an incident or change to create a task, or `I` on a case to create its incident.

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

## Made with AI

**spc is an AI-created solution**, built to make everyday ServiceNow work feel a little less like work.
