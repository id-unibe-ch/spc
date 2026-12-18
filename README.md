# ✨ The Service Portal, at your fingertips

> **Here comes the solution you’ve been waiting for.**
>
> Meet **spc**: a simpler way to keep up with University of Bern incidents and cases — right from your terminal.

Browse tickets, find the details that matter, and take action without hopping between screens. Prefer a visual workflow? Open the built-in terminal interface and work through your queue there.

## Get started

### Install with Nix

If you have [Nix](https://nixos.org/download/) installed, add `spc` to your user profile:

```sh
nix profile install github:id-unibe-ch/spc
```

Nix installs include Google Chrome and a matching ChromeDriver for `spc login`.
Google Chrome has an unfree license; this flake permits it only for that package.
Compatible browser and driver executables already on your `PATH` take precedence.

Or try it without installing:

```sh
nix run github:id-unibe-ch/spc -- --help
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

If you install a standalone release archive instead of using Nix, install
**Google Chrome** and make **ChromeDriver** available on your `PATH`.

## Your first steps

Sign in to your University of Bern ServiceNow portal. Replace the example URL with your portal address:

```sh
spc login https://your-service-portal.example
spc info
spc status
```

The sign-in opens a browser. Once you finish signing in, `spc` saves your session securely in your system keychain.
`spc info` checks the saved login. `spc status` shows your 20 newest active
incidents and UniBe cases assigned directly to you, plus 20 per type assigned
to your groups (without repeating your own tickets). Sections appear side by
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

The source pane separates **Built-in** views from ServiceNow **My lists**. A saved task list shows incidents and UniBe cases together, with a type beside each ticket; other task types are excluded. Press `f` to filter a mixed list by ticket type (All, Incidents, or UniBe cases). State filtering is available after choosing one type. Other-table lists are shown but unavailable. Filters, search, and sort refine a saved list without changing it in ServiceNow. Saved grouping appears as a flat list with a notice; OR/NQ conditions show an error rather than unrestricted results.

### Use quick commands

```sh
spc incident list
spc incident show INC0012345
spc case list
spc case show UniBe0003963 --timeline
```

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

Before an update is sent, `spc` shows you a preview and asks you to confirm. Work notes are internal; replies are visible to the customer. For notes and replies, your editor opens so you can write comfortably.

To see all options for any command, add `--help`:

```sh
spc --help
spc incident --help
spc case --help
```

## Made with AI

**spc is an AI-created solution**, built to make everyday ServiceNow work feel a little less like work.
