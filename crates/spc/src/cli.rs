use clap::{Parser, Subcommand};

use crate::commands::{
    github::GithubCommand,
    info::InfoCommand,
    login::LoginCommand,
    logout::LogoutCommand,
    queue::QueueCommand,
    status::StatusCommand,
    ticket::{
        CaseCommand, ChangeCommand, IncidentCommand, OutageCommand, ProblemCommand, TaskCommand,
    },
    ui::UiCommand,
};
use spc_core::daemon::DaemonCommand;
use spc_core::ticket::TicketKind;

#[derive(Debug, Parser)]
#[command(version, about = "Service portal CLI")]
pub struct Cli {
    /// Allow changes on portal builds spc was not tested against
    #[arg(long, global = true)]
    pub ignore_version: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    #[command(name = "__github", hide = true)]
    Github(GithubCommand),
    /// Log in via browser and save the session
    Login(LoginCommand),
    /// Remove the saved login from the system keychain
    Logout(LogoutCommand),
    /// Check whether the saved session is still valid
    Info(InfoCommand),
    /// Show active tickets assigned to you and your groups
    Status(StatusCommand),
    /// Work through tickets needing attention across your assignments and groups
    Queue(QueueCommand),
    /// Manage incidents
    Incident(IncidentCommand),
    /// Manage UniBe cases
    Case(CaseCommand),
    /// Manage incident tasks (TASK…)
    Task(TaskCommand),
    /// Manage change requests (CHG…)
    Change(ChangeCommand),
    /// Manage change tasks (CTASK…)
    ChangeTask(TaskCommand),
    /// Browse problems (PRB…; read-only)
    Problem(ProblemCommand),
    /// Browse outages (OUT…; read-only)
    Outage(OutageCommand),
    /// Browse and work on tickets in a terminal UI
    Ui(UiCommand),
    /// Watch your tickets and show desktop notifications (runs in the foreground)
    Daemon(DaemonCommand),
}

impl Command {
    pub async fn run(self) -> anyhow::Result<()> {
        match self {
            Command::Github(cmd) => cmd.run().await,
            Command::Login(cmd) => cmd.run().await,
            Command::Logout(cmd) => cmd.run().await,
            Command::Info(cmd) => cmd.run().await,
            Command::Status(cmd) => cmd.run().await,
            Command::Queue(cmd) => cmd.run().await,
            Command::Incident(cmd) => cmd.run().await,
            Command::Case(cmd) => cmd.run().await,
            Command::Task(cmd) => cmd.run(TicketKind::IncidentTask).await,
            Command::Change(cmd) => cmd.run().await,
            Command::ChangeTask(cmd) => cmd.run(TicketKind::ChangeTask).await,
            Command::Problem(cmd) => cmd.run().await,
            Command::Outage(cmd) => cmd.run().await,
            Command::Ui(cmd) => cmd.run().await,
            Command::Daemon(cmd) => cmd.run().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{Cli, Command};

    #[test]
    fn parses_status_command() {
        let cli = Cli::try_parse_from(["spc", "status"]).unwrap();
        assert!(matches!(cli.command, Command::Status(_)));
        assert!(Cli::try_parse_from(["spc", "status", "--url", "https://example.com"]).is_err());
        let cli = Cli::try_parse_from(["spc", "status", "--watch"]).unwrap();
        assert!(matches!(cli.command, Command::Status(cmd) if cmd.watch == Some(30)));
        let cli = Cli::try_parse_from(["spc", "status", "--watch", "10"]).unwrap();
        assert!(matches!(cli.command, Command::Status(cmd) if cmd.watch == Some(10)));
        for value in ["0", "-1", "abc"] {
            assert!(Cli::try_parse_from(["spc", "status", "--watch", value]).is_err());
        }
    }

    #[test]
    fn parses_queue_list_and_work_dialog() {
        for args in [&["spc", "queue"][..], &["spc", "queue", "work"][..]] {
            assert!(matches!(
                Cli::try_parse_from(args).unwrap().command,
                Command::Queue(_)
            ));
        }
        assert!(Cli::try_parse_from(["spc", "queue", "unknown"]).is_err());
    }

    #[test]
    fn ignore_version_is_global() {
        assert!(
            !Cli::try_parse_from(["spc", "status"])
                .unwrap()
                .ignore_version
        );
        for args in [
            &["spc", "--ignore-version", "status"][..],
            &[
                "spc",
                "incident",
                "work-note",
                "INC001",
                "-m",
                "x",
                "--ignore-version",
            ],
        ] {
            assert!(
                Cli::try_parse_from(args).unwrap().ignore_version,
                "{args:?}"
            );
        }
    }

    #[test]
    fn parses_info_without_arguments() {
        let cli = Cli::try_parse_from(["spc", "info"]).unwrap();
        assert!(matches!(cli.command, Command::Info(_)));
        assert!(Cli::try_parse_from(["spc", "info", "--watch"]).is_err());
    }

    #[test]
    fn login_requires_positional_url() {
        assert!(Cli::try_parse_from(["spc", "login"]).is_err());
        let cli = Cli::try_parse_from(["spc", "login", "https://example.com"]).unwrap();
        assert!(matches!(cli.command, Command::Login(cmd) if !cmd.chrome));
        assert!(Cli::try_parse_from(["spc", "login", "--url", "https://example.com"]).is_err());
        let cli = Cli::try_parse_from(["spc", "login", "--chrome", "https://example.com"]).unwrap();
        assert!(matches!(cli.command, Command::Login(cmd) if cmd.chrome));
    }

    #[test]
    fn parses_logout_command_without_arguments() {
        let cli = Cli::try_parse_from(["spc", "logout"]).unwrap();
        assert!(matches!(cli.command, Command::Logout(_)));
        assert!(Cli::try_parse_from(["spc", "logout", "extra"]).is_err());
    }

    #[test]
    fn parses_ui_command() {
        let cli = Cli::try_parse_from(["spc", "ui"]).unwrap();
        assert!(matches!(cli.command, Command::Ui(_)));
        assert!(Cli::try_parse_from(["spc", "ui", "INC001"]).is_err());
    }

    #[test]
    fn incident_images_accepts_optional_positive_open_index() {
        assert!(Cli::try_parse_from(["spc", "incident", "images", "INC001"]).is_ok());
        assert!(
            Cli::try_parse_from(["spc", "incident", "images", "INC001", "--open", "2"]).is_ok()
        );
        assert!(
            Cli::try_parse_from(["spc", "incident", "images", "INC001", "--open", "0"]).is_err()
        );
        assert!(Cli::try_parse_from(["spc", "incident", "images"]).is_err());
    }

    #[test]
    fn attachments_are_available_for_every_ticket_kind() {
        for kind in [
            "incident",
            "case",
            "task",
            "change",
            "change-task",
            "problem",
            "outage",
        ] {
            assert!(Cli::try_parse_from(["spc", kind, "attachments", "INC001"]).is_ok());
            assert!(
                Cli::try_parse_from([
                    "spc",
                    kind,
                    "attachments",
                    "INC001",
                    "--download",
                    "2",
                    "--output",
                    "report.pdf",
                ])
                .is_ok()
            );
            assert!(
                Cli::try_parse_from(["spc", kind, "attachments", "INC001", "--open", "1",]).is_ok()
            );
        }
        assert!(
            Cli::try_parse_from([
                "spc",
                "incident",
                "attachments",
                "INC001",
                "--download",
                "0",
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "spc",
                "incident",
                "attachments",
                "INC001",
                "--download",
                "1",
                "--open",
                "1",
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "spc",
                "incident",
                "attachments",
                "INC001",
                "--output",
                "report.pdf",
            ])
            .is_err()
        );
    }

    #[test]
    fn tasks_support_only_their_actions_and_links_are_per_kind() {
        for args in [
            &["spc", "task", "list", "--assigned-to-me"][..],
            &["spc", "task", "show", "TASK001", "--format", "json"],
            &["spc", "task", "work-note", "TASK001", "-m", "x"],
            &["spc", "task", "assignment-group", "TASK001"],
            &["spc", "task", "assigned-to", "TASK001", "--me"],
            &["spc", "task", "resolve", "TASK001"],
            &[
                "spc",
                "incident",
                "create-task",
                "INC001",
                "--group",
                "Desk",
            ],
            &["spc", "case", "create-incident", "UniBe001", "-s", "x"],
            &["spc", "incident", "create"],
            &["spc", "change-task", "list", "--assigned-to-group"],
            &["spc", "change-task", "show", "CTASK001", "--format", "json"],
            &[
                "spc",
                "change-task",
                "resolve",
                "CTASK001",
                "--code",
                "successful",
            ],
            &["spc", "change-task", "assigned-to", "CTASK001", "--me"],
            &[
                "spc",
                "change",
                "create-task",
                "CHG001",
                "--type",
                "implementation",
                "--group",
                "Network",
            ],
        ] {
            assert!(Cli::try_parse_from(args).is_ok(), "{args:?}");
        }
        for args in [
            &["spc", "task", "reply", "TASK001"][..],
            &["spc", "task", "categorize", "TASK001"],
            &["spc", "task", "images", "TASK001"],
            &["spc", "task", "create"],
            &["spc", "case", "create-task", "UniBe001"],
            &["spc", "incident", "create-incident", "INC001"],
            &["spc", "incident", "create-task"],
            &[
                "spc",
                "incident",
                "create-task",
                "INC001",
                "--type",
                "planning",
            ],
            &["spc", "change-task", "reply", "CTASK001"],
            &["spc", "change-task", "create"],
            &["spc", "change-task", "transition", "CTASK001"],
            &["spc", "change-task", "create-task", "CTASK001"],
        ] {
            assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn problems_are_only_listed_and_shown() {
        for args in [
            &["spc", "problem", "list", "--assigned-to-group", "--all"][..],
            &["spc", "problem", "show", "PRB0040111", "--timeline"],
            &["spc", "problem", "show", "PRB0040111", "--format", "json"],
            &["spc", "problem", "images", "PRB0040111", "--open", "1"],
        ] {
            let cli = Cli::try_parse_from(args).unwrap_or_else(|e| panic!("{args:?}: {e}"));
            assert!(matches!(cli.command, Command::Problem(_)), "{args:?}");
        }

        for args in [
            &["spc", "problem", "create"][..],
            &["spc", "problem", "work-note", "PRB001", "-m", "x"],
            &["spc", "problem", "reply", "PRB001", "-m", "x"],
            &["spc", "problem", "resolve", "PRB001"],
            &["spc", "problem", "assignment-group", "PRB001"],
            &["spc", "problem", "assigned-to", "PRB001", "--me"],
            &["spc", "problem", "categorize", "PRB001"],
            &["spc", "problem", "transition", "PRB001"],
            &["spc", "problem", "create-task", "PRB001"],
        ] {
            assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn outages_are_only_listed_and_shown() {
        for args in [
            &["spc", "outage", "list", "--all"][..],
            &["spc", "outage", "show", "OUT0001072"],
            &["spc", "outage", "show", "OUT0001072", "--format", "json"],
            &["spc", "outage", "images", "OUT0001072"],
        ] {
            assert!(matches!(
                Cli::try_parse_from(args).unwrap().command,
                Command::Outage(_)
            ));
        }
        for args in [
            &["spc", "outage", "create"][..],
            &["spc", "outage", "work-note", "OUT0001072", "-m", "x"],
            &["spc", "outage", "assignment-group", "OUT0001072"],
            &["spc", "outage", "resolve", "OUT0001072"],
        ] {
            assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn incident_rejects_unknown_actions_and_invalid_list_args() {
        assert!(Cli::try_parse_from(["spc", "incident", "list", "--offset", "5"]).is_ok());
        assert!(
            Cli::try_parse_from(["spc", "incident", "show", "INC001", "--format", "json"]).is_ok()
        );
        assert!(Cli::try_parse_from(["spc", "incident", "show", "INC001", "--timeline"]).is_ok());
        for args in [
            &["spc", "incident", "show", "INC001", "--open"][..],
            &["spc", "case", "show", "UniBe001", "--open"],
            &["spc", "task", "show", "TASK001", "--open"],
            &[
                "spc",
                "incident",
                "show",
                "INC001",
                "--open",
                "--format",
                "json",
                "--timeline",
            ],
        ] {
            assert!(Cli::try_parse_from(args).is_ok(), "{args:?}");
        }
        for args in [
            &["spc", "incident", "list", "--limit", "0"][..],
            &["spc", "incident", "list", "--state", "new"],
            &["spc", "incident", "create", "INC001"],
            &["spc", "incident", "update", "INC001"],
        ] {
            assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn list_accepts_filters_flags_and_sort() {
        for args in [
            &[
                "spc",
                "incident",
                "list",
                "-f",
                "assignee:me",
                "--filter",
                "state:new vpn",
                "-s",
                "printer",
                "--assigned-to-me",
                "--assigned-to-group",
                "--all",
                "--sort",
                "assignment-group",
                "--sort-direction",
                "DESC",
            ][..],
            &[
                "spc",
                "case",
                "list",
                "--sort",
                "priority",
                "--sort-direction",
                "asc",
            ],
            &["spc", "case", "list", "-f", "-group:mine", "--all"],
        ] {
            assert!(Cli::try_parse_from(args).is_ok(), "{args:?}");
        }
        for args in [
            &["spc", "incident", "list", "--sort", "opened_at"][..],
            &["spc", "incident", "list", "--sort-direction", "up"],
            &[
                "spc",
                "incident",
                "list",
                "--assigned-to-group",
                "Service Desk",
            ],
        ] {
            assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn parses_journal_and_resolve_commands() {
        for args in [
            &["spc", "incident", "work-note", "INC001"][..],
            &["spc", "incident", "work-note", "INC001", "-m", "checked"],
            &["spc", "incident", "reply", "INC001", "--message", "Hi"],
            &["spc", "incident", "resolve", "INC001"],
            &[
                "spc",
                "incident",
                "resolve",
                "INC001",
                "--code",
                "Known error",
                "-m",
                "Fixed",
            ],
            &["spc", "incident", "categorize", "INC001"],
            &["spc", "incident", "create"],
            &[
                "spc",
                "case",
                "create",
                "-s",
                "Printer jam",
                "-m",
                "Details",
                "--affected-user",
                "Muster",
                "--channel",
                "phone",
                "--competence-center",
                "IT",
                "--service",
                "Printing",
                "--offering",
                "Office",
                "--group",
                "Desk",
            ],
            &[
                "spc",
                "case",
                "categorize",
                "UniBe001",
                "-m",
                "Recategorized",
            ],
            &[
                "spc",
                "incident",
                "assignment-group",
                "INC001",
                "-m",
                "Move",
            ],
        ] {
            assert!(Cli::try_parse_from(args).is_ok(), "{args:?}");
        }
        for args in [
            &["spc", "incident", "work-note"][..],
            &["spc", "incident", "categorize"],
            &["spc", "incident", "reply", "INC001", "--code", "x"],
            &["spc", "incident", "resolve"],
        ] {
            assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn reminder_is_available_only_for_writable_ticket_commands() {
        for (command, number) in [
            ("incident", "INC001"),
            ("case", "UniBe001"),
            ("task", "TASK001"),
            ("change", "CHG001"),
            ("change-task", "CTASK001"),
        ] {
            assert!(
                Cli::try_parse_from(["spc", command, "remind-me", number]).is_ok(),
                "{command}"
            );
            assert!(
                Cli::try_parse_from([
                    "spc",
                    command,
                    "remind-me",
                    number,
                    "--at",
                    "2099-01-15 10:30"
                ])
                .is_ok(),
                "{command}"
            );
        }
        for command in ["problem", "outage"] {
            assert!(
                Cli::try_parse_from(["spc", command, "remind-me", "NUMBER"]).is_err(),
                "{command}"
            );
        }
    }

    #[test]
    fn case_command_offers_the_incident_actions() {
        for args in [
            &["spc", "case", "list", "--limit", "5"][..],
            &["spc", "case", "show", "UniBe0003963", "--timeline"],
            &["spc", "case", "images", "UniBe0003963", "--open", "1"],
            &["spc", "case", "assignment-group", "UniBe0003963", "-m", "x"],
            &["spc", "case", "assigned-to", "UniBe0003963", "--me"],
            &["spc", "case", "work-note", "UniBe0003963", "-m", "x"],
            &["spc", "case", "reply", "UniBe0003963", "-m", "x"],
            &["spc", "case", "resolve", "UniBe0003963", "--code", "Solved"],
        ] {
            let cli = Cli::try_parse_from(args).unwrap_or_else(|e| panic!("{args:?}: {e}"));
            assert!(matches!(cli.command, Command::Case(_)), "{args:?}");
        }
        assert!(Cli::try_parse_from(["spc", "case", "show"]).is_err());
    }

    #[test]
    fn parses_assignment_commands() {
        assert!(Cli::try_parse_from(["spc", "incident", "assignment-group", "INC001"]).is_ok());
        assert!(Cli::try_parse_from(["spc", "incident", "assigned-to", "INC001"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "spc",
                "incident",
                "assignment-group",
                "INC001",
                "--work-note",
                "Escalating"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["spc", "incident", "assigned-to", "INC001", "--me"]).is_ok());
        for args in [
            &["spc", "incident", "assignment-group"][..],
            &["spc", "incident", "assigned-to", "--me"],
            &["spc", "incident", "assignment-group", "INC001", "--me"],
        ] {
            assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn change_command_offers_the_change_actions() {
        for args in [
            &["spc", "change", "list", "--filter", "state:new"][..],
            &["spc", "change", "show", "CHG0030001", "--timeline"],
            &[
                "spc", "change", "create", "--type", "normal", "--ci", "web", "-s", "x",
            ],
            &[
                "spc",
                "change",
                "create",
                "--start",
                "2026-01-01 08:00",
                "--end",
                "now",
            ],
            &["spc", "change", "transition", "CHG0030001"],
            &[
                "spc",
                "change",
                "transition",
                "CHG0030001",
                "Closed",
                "--close-code",
                "successful",
                "-m",
                "ok",
            ],
            &["spc", "change", "work-note", "CHG0030001", "-m", "x"],
            &["spc", "change", "assignment-group", "CHG0030001"],
            &["spc", "change", "assigned-to", "CHG0030001", "--me"],
            &["spc", "change", "start", "CHG0030001"],
            &["spc", "change", "finish", "CHG0030001", "--at", "now"],
            &["spc", "change", "plan", "CHG0030001", "backout", "-m", "x"],
            &["spc", "change", "plan", "CHG0030001"],
            &["spc", "change", "schedule", "CHG0030001", "--start", "now"],
            &[
                "spc",
                "case",
                "create-change",
                "UniBe0003963",
                "--type",
                "emergency",
            ],
            &["spc", "incident", "create-change", "INC0012345", "-s", "x"],
        ] {
            assert!(Cli::try_parse_from(args).is_ok(), "{args:?}");
        }
        for args in [
            &["spc", "change", "resolve", "CHG0030001"][..],
            &["spc", "change", "reply", "CHG0030001"],
            &["spc", "task", "create-change", "TASK001"],
            &["spc", "change", "categorize", "CHG0030001"],
            &["spc", "change", "images", "CHG0030001"],
            &["spc", "change", "plan", "CHG0030001", "budget"],
            &["spc", "change", "plan", "CHG0030001", "-m", "x"],
            &["spc", "change", "transition"],
        ] {
            assert!(Cli::try_parse_from(args).is_err(), "{args:?}");
        }
    }
}
