use std::io::Write;
use std::process::Command;

use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use spc_core::actions::{self, Interaction};
use spc_core::client::ServiceNowClient;
use spc_core::credentials::KeyringCredentialStore;
use spc_core::editor::{self, Header};
use spc_core::journal::{self, JournalEntry, JournalKind};
use spc_core::ticket::{Ticket, TicketKind, normalize_number};
use url::Url;

use super::ticket::{Terminal, ticket_browser_url};

#[derive(Debug, Args)]
pub struct GithubCommand {
    #[command(subcommand)]
    action: GithubAction,
}

#[derive(Debug, Subcommand)]
enum GithubAction {
    /// Create an issue from a ticket and start development.
    Develop {
        /// Service portal ticket number.
        number: String,
        /// Check out the new branch.
        #[arg(short, long)]
        checkout: bool,
    },
}

impl GithubCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        match self.action {
            GithubAction::Develop { number, checkout } => develop(&number, checkout).await,
        }
    }
}

fn ticket_kind(number: &str) -> anyhow::Result<TicketKind> {
    let upper = number.trim().to_ascii_uppercase();
    let (prefix, kind) = [
        ("CTASK", TicketKind::ChangeTask),
        ("TASK", TicketKind::IncidentTask),
        ("UNIBE", TicketKind::UniBeCase),
        ("INC", TicketKind::Incident),
        ("CHG", TicketKind::Change),
    ]
    .into_iter()
    .find(|(prefix, _)| upper.starts_with(prefix))
    .context("unsupported ticket number; expected INC, UniBe, TASK, CHG or CTASK")?;
    if upper[prefix.len()..].is_empty()
        || !upper[prefix.len()..]
            .bytes()
            .all(|byte| byte.is_ascii_digit())
    {
        bail!("invalid ticket number");
    }
    Ok(kind)
}

fn draft(text: &str) -> anyhow::Result<(&str, &str)> {
    let (title, body) = text.split_once('\n').unwrap_or((text, ""));
    let title = title
        .strip_prefix("Title:")
        .context("first line must start with `Title:`")?
        .trim();
    if title.is_empty() {
        bail!("issue title must not be empty");
    }
    Ok((title, body.trim()))
}

async fn develop(number: &str, checkout: bool) -> anyhow::Result<()> {
    let kind = ticket_kind(number)?;
    let number = normalize_number(kind, number)?;
    kind.ensure_writable()?;
    let client = super::connect(&KeyringCredentialStore::load()?).await?;
    client.ensure_supported()?;
    let ticket = client.ticket(kind, number).await?;
    let portal_url = ticket_browser_url(client.base_url(), kind, &ticket)?;
    let activity = actions::load_activity(&client, kind, &ticket, false, &mut |warning| {
        eprintln!("warning: {warning}");
    })
    .await;
    let mut header = Header::new()
        .entry("help", "First line: Title: followed by the issue title. Remaining lines: issue body. This frontmatter is not published.")
        .entry("ticket", &ticket.number);
    for (key, value) in journal::editor_context(kind, &ticket, &activity) {
        header.push(key, value);
    }
    let initial = format!(
        "Title: {}\n\nThis issue is generated from [{}]({portal_url}).",
        ticket.short_description.replace(['\r', '\n'], " "),
        ticket.number
    );
    let Some(text) = editor::edit_with_required_header(&initial, &header)? else {
        bail!("empty draft or missing closing frontmatter; nothing was sent");
    };
    let (title, body) = draft(&text)?;
    let issue_url = create_issue(title, body, gh_command())?;
    println!("Created GitHub issue: {issue_url}");
    complete_issue(
        &client,
        kind,
        &ticket,
        &issue_url,
        checkout,
        &mut Terminal,
        run_develop,
    )
    .await
}

fn create_issue(title: &str, body: &str, mut command: Command) -> anyhow::Result<String> {
    let file = tempfile::NamedTempFile::new()
        .context("failed to create issue body file")?
        .into_temp_path();
    std::fs::File::create(&file)?.write_all(body.as_bytes())?;
    let output = command
        .args(["issue", "create", "--title", title, "--body-file"])
        .arg(&file)
        .output()
        .context("failed to run gh issue create")?;
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        eprint!("{}", String::from_utf8_lossy(&output.stdout));
        bail!("gh issue create failed; check GitHub before retrying");
    }
    let result = String::from_utf8(output.stdout).context("gh returned a non-UTF-8 issue URL")?;
    let issue_url = result.trim();
    let parsed = Url::parse(issue_url).with_context(|| {
        format!("gh returned an invalid issue URL: {issue_url}; check GitHub before retrying")
    })?;
    if !matches!(parsed.scheme(), "https" | "http") || parsed.host_str().is_none() {
        bail!("gh returned an invalid issue URL; check GitHub before retrying: {issue_url}");
    }
    Ok(issue_url.to_owned())
}

fn gh_command() -> Command {
    Command::new(std::env::var_os("GH_PATH").unwrap_or_else(|| "gh".into()))
}

async fn complete_issue(
    client: &ServiceNowClient,
    kind: TicketKind,
    ticket: &Ticket,
    issue_url: &str,
    checkout: bool,
    ui: &mut impl Interaction,
    run: impl FnOnce(&str, bool) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let note = JournalEntry::new(JournalKind::WorkNote, &format!("GitHub issue: {issue_url}"))?;
    let recovery = || {
        format!(
            "Issue already created: {issue_url}\nAdd the backlink with `spc {} work-note {} -m 'GitHub issue: {issue_url}'`, then run `gh issue develop {issue_url}{}`.",
            kind.command(),
            ticket.number,
            if checkout { " -c" } else { "" }
        )
    };
    if !ui
        .confirm(
            format!("{}\n\n{}", ticket.number, note.text),
            "Add this work note?",
        )
        .await
        .with_context(recovery)?
    {
        bail!("work note cancelled\n{}", recovery());
    }
    client
        .add_journal(kind, &ticket.sys_id, &note)
        .await
        .with_context(recovery)?;
    run(issue_url, checkout)
}

fn run_develop(issue_url: &str, checkout: bool) -> anyhow::Result<()> {
    run_develop_with(gh_command(), issue_url, checkout)
}

fn run_develop_with(command: Command, issue_url: &str, checkout: bool) -> anyhow::Result<()> {
    let mut command = develop_command(command, issue_url, checkout);
    let status = command.status().with_context(|| {
        format!(
            "failed to run gh issue develop; retry: gh issue develop {issue_url}{}",
            if checkout { " -c" } else { "" }
        )
    })?;
    if !status.success() {
        bail!(
            "gh issue develop failed; retry: gh issue develop {issue_url}{}",
            if checkout { " -c" } else { "" }
        );
    }
    Ok(())
}

fn develop_command(mut command: Command, issue_url: &str, checkout: bool) -> Command {
    command.args(["issue", "develop", issue_url]);
    if checkout {
        command.arg("-c");
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use mockito::{Matcher, Server};
    use spc_core::credentials::LoginProfile;

    struct Confirm(bool);

    impl Interaction for Confirm {
        async fn pick(
            &mut self,
            _: &str,
            _: Vec<String>,
            _: usize,
        ) -> anyhow::Result<Option<usize>> {
            unreachable!()
        }

        async fn input(&mut self, _: &str, _: &str) -> anyhow::Result<Option<String>> {
            unreachable!()
        }

        async fn compose(&mut self, _: &str, _: Header) -> anyhow::Result<Option<String>> {
            unreachable!()
        }

        async fn confirm(&mut self, _: String, _: &str) -> anyhow::Result<bool> {
            Ok(self.0)
        }

        fn info(&mut self, _: String) {}

        fn warn(&mut self, _: String) {}
    }

    fn ticket() -> Ticket {
        serde_json::from_value(serde_json::json!({
            "sys_id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "number": "INC001"
        }))
        .unwrap()
    }

    fn client(server: &Server) -> ServiceNowClient {
        ServiceNowClient::new(&LoginProfile::new(
            server.url(),
            "token".into(),
            "cookie".into(),
        ))
        .unwrap()
    }

    #[test]
    fn ticket_types_are_validated() {
        assert_eq!(ticket_kind("CTASK123").unwrap(), TicketKind::ChangeTask);
        assert_eq!(ticket_kind("UniBe123").unwrap(), TicketKind::UniBeCase);
        assert!(ticket_kind("PRB123").is_err());
        assert!(ticket_kind("INC123^x").is_err());
    }

    #[test]
    fn draft_requires_title_and_preserves_body() {
        assert_eq!(
            draft("Title: Example\n\nBody\n").unwrap(),
            ("Example", "Body")
        );
        assert!(draft("Title:\nBody").is_err());
        assert!(draft("Body").is_err());
    }

    #[test]
    fn develop_arguments_forward_only_checkout() {
        for checkout in [false, true] {
            let command = develop_command(Command::new("gh"), "https://example.test/1", checkout);
            let args: Vec<_> = command
                .get_args()
                .map(|arg| arg.to_str().unwrap())
                .collect();
            let mut expected = vec!["issue", "develop", "https://example.test/1"];
            if checkout {
                expected.push("-c");
            }
            assert_eq!(args, expected);
        }
    }

    #[cfg(unix)]
    #[test]
    fn creates_issue_with_title_and_body_and_reports_failures() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            r#"test "$1" = issue && test "$2" = create && test "$3" = --title &&
               test "$4" = "Fix issue" && test "$5" = --body-file &&
               test "$(cat "$6")" = "Issue body" &&
               printf '%s\n' https://github.com/acme/project/issues/42"#,
            "mock-gh",
        ]);
        assert_eq!(
            create_issue("Fix issue", "Issue body", command).unwrap(),
            "https://github.com/acme/project/issues/42"
        );
        let mut failed = Command::new("sh");
        failed.args(["-c", "exit 1"]);
        assert!(create_issue("Title", "Body", failed).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn develop_failure_reports_retry_without_creating_again() {
        let mut command = Command::new("sh");
        command.args(["-c", "exit 1", "mock-gh"]);
        let error = run_develop_with(command, "https://github.com/acme/project/issues/42", true)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("gh issue develop https://github.com/acme/project/issues/42 -c")
        );
    }

    #[tokio::test]
    async fn cancellation_never_updates_or_develops() {
        let mut server = Server::new_async().await;
        let patch = server
            .mock("PATCH", Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let error = complete_issue(
            &client(&server),
            TicketKind::Incident,
            &ticket(),
            "https://github.com/acme/project/issues/42",
            true,
            &mut Confirm(false),
            |_, _| panic!("must not develop"),
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("https://github.com/acme/project/issues/42"));
        patch.assert_async().await;
    }

    #[tokio::test]
    async fn confirms_backlink_before_developing() {
        let mut server = Server::new_async().await;
        let patch = server
            .mock(
                "PATCH",
                "/api/now/v2/table/incident/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            )
            .match_query(Matcher::Any)
            .match_body(Matcher::Json(serde_json::json!({
                "work_notes": "GitHub issue: https://github.com/acme/project/issues/42"
            })))
            .with_body(r#"{"result":{"number":"INC001"}}"#)
            .expect(1)
            .create_async()
            .await;
        complete_issue(
            &client(&server),
            TicketKind::Incident,
            &ticket(),
            "https://github.com/acme/project/issues/42",
            true,
            &mut Confirm(true),
            |url, checkout| {
                patch.assert();
                assert_eq!(url, "https://github.com/acme/project/issues/42");
                assert!(checkout);
                Ok(())
            },
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn failed_backlink_never_develops_and_reports_recovery() {
        let mut server = Server::new_async().await;
        let patch = server
            .mock("PATCH", Matcher::Any)
            .with_status(403)
            .create_async()
            .await;
        let error = complete_issue(
            &client(&server),
            TicketKind::Incident,
            &ticket(),
            "https://github.com/acme/project/issues/42",
            false,
            &mut Confirm(true),
            |_, _| panic!("must not develop"),
        )
        .await
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("work-note INC001"));
        assert!(message.contains("https://github.com/acme/project/issues/42"));
        patch.assert_async().await;
    }
}
