use std::cell::RefCell;
use std::convert::Infallible;
use std::time::Duration;

use anyhow::{Context, bail};
use clap::Args;
use tokio::time::Instant;

use crate::amb::{self, Bus};
use crate::client::{ServiceNowClient, assignee_clause, is_session_rejected};
use crate::config::{DaemonConfig, Transport};
use crate::credentials::KeyringCredentialStore;
use crate::daemon_lock;
use crate::images::is_valid_sys_id;
use crate::notifier;
use crate::query::OUTAGE_ACTIVE_QUERY;
use crate::ticket::{TicketKind, WATCHER_FIELDS};
use crate::watch::Watcher;

/// Base table of every watched kind; its record watcher also reports their changes.
const WATCHED_TABLE: &str = "task";
/// Tickets loaded per kind; the most recently updated ones are compared.
const WATCH_LIMIT: u32 = 100;
/// Full reload while connected to the message bus, in case an event was missed.
const BUS_RESYNC: Duration = Duration::from_secs(300);
/// Events often come in bursts (several fields saved one after another).
const DEBOUNCE: Duration = Duration::from_secs(2);
const MAX_RETRY: Duration = Duration::from_secs(300);
/// A session rejected again this soon after signing in again ends the daemon.
const RENEW_INTERVAL: Duration = Duration::from_secs(300);
/// How often the release check runs; it queries GitHub at most once a day (cached).
const UPDATE_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Debug, Args)]
pub struct DaemonCommand {
    /// How to learn about changes (default from config, else `auto`)
    #[arg(long, value_enum)]
    transport: Option<Transport>,
    /// Seconds between polls when not using the message bus (default from config, else 60)
    #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
    interval: Option<u64>,
    /// Show a sample notification and exit
    #[arg(long)]
    test_notification: bool,
    /// Started by `spc ui`: exit when stdin closes and quietly when another daemon runs
    #[arg(long, hide = true)]
    managed: bool,
}

struct Daemon {
    client: ServiceNowClient,
    config: DaemonConfig,
    user_sys_id: String,
    groups: Vec<String>,
    /// Only borrowed briefly (never across an await), so the bus can keep borrowing the client.
    watcher: RefCell<Watcher>,
}

impl DaemonCommand {
    pub async fn run(self) -> anyhow::Result<()> {
        if self.test_notification {
            return notifier::show(
                "spc".to_owned(),
                "Desktop notifications from spc work.".to_owned(),
            )
            .await;
        }
        let lock_path = daemon_lock::path()?;
        let Some(_lock) = daemon_lock::acquire(&lock_path)? else {
            let pid = daemon_lock::holder_pid(&lock_path)
                .map(|pid| format!(" (pid {pid})"))
                .unwrap_or_default();
            if self.managed {
                log(&format!("spc daemon is already running{pid}"));
                return Ok(());
            }
            bail!("spc daemon is already running{pid}");
        };
        if !self.managed {
            return self.watch().await;
        }
        let closed = stdin_closed();
        tokio::select! {
            result = self.watch() => result,
            _ = closed => {
                log("stopping: spc ui exited");
                Ok(())
            }
        }
    }

    async fn watch(self) -> anyhow::Result<()> {
        let mut config = DaemonConfig::load()?;
        if let Some(transport) = self.transport {
            config.transport = transport;
        }
        if let Some(interval) = self.interval {
            config.poll_interval = interval;
        }
        let profile = KeyringCredentialStore::load()
            .context("cannot watch tickets without a saved login; run `spc login` first")?;
        let (client, user, user_sys_id) = sign_in(&profile).await?;
        let groups = client
            .user_groups(&user_sys_id)
            .await
            .context("failed to load your assignment groups")?;
        let watcher = Watcher::new(
            user_sys_id.clone(),
            user.user_name.clone().unwrap_or_default(),
            groups.clone(),
            config.notify,
        );
        let mut daemon = Daemon {
            client,
            config,
            user_sys_id,
            groups,
            watcher: RefCell::new(watcher),
        };
        log(&format!(
            "watching {} for {} ({} groups)",
            daemon
                .config
                .kinds
                .iter()
                .map(|kind| kind.plural())
                .collect::<Vec<_>>()
                .join(", "),
            user.name(),
            daemon.groups.len()
        ));
        let updates = tokio::spawn(watch_updates());
        daemon.refresh(&daemon.config.kinds.clone()).await?;

        let result = daemon.watch().await;
        if let Err(error) = &result
            && is_session_rejected(error)
        {
            let _ = notifier::show(
                "spc daemon stopped".to_owned(),
                "The ServiceNow login expired; run `spc login`.".to_owned(),
            )
            .await;
        }
        updates.abort();
        result
    }
}

/// Connects with the saved login and validates it through the current user.
async fn sign_in(
    profile: &crate::credentials::LoginProfile,
) -> anyhow::Result<(ServiceNowClient, crate::client::CurrentUser, String)> {
    let client = crate::session::connect(profile).await?;
    if let Some(message) = client
        .compatibility()
        .and_then(|compatibility| compatibility.message(crate::instance::ignore_version()))
    {
        log(&format!("warning: {message}"));
    }
    let user = client
        .current_user()
        .await
        .context("the saved session is not valid; run `spc login` again")?;
    let user_sys_id = user
        .user_sys_id
        .clone()
        .filter(|id| is_valid_sys_id(id))
        .context("current user response has no valid user sys_id")?;
    Ok((client, user, user_sys_id))
}

/// Resolves when stdin reaches its end or fails, i.e. when the starting `spc ui` is gone.
fn stdin_closed() -> tokio::sync::oneshot::Receiver<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        let _ = tx.send(());
    });
    rx
}

/// Logs and notifies once per newer spc release.
async fn watch_updates() {
    let mut notified = None;
    loop {
        if let Some(update) = crate::update::check().await
            && notified.as_ref() != Some(&update.latest)
        {
            log(&format!("warning: {update}"));
            let _ = notifier::show("spc update available".to_owned(), update.to_string()).await;
            notified = Some(update.latest);
        }
        tokio::time::sleep(UPDATE_INTERVAL).await;
    }
}

impl Daemon {
    fn watch_query(&self) -> String {
        watch_query(&self.user_sys_id, &self.groups, self.config.notify.watched)
    }

    /// Follows changes until the session is rejected. A rejected session is renewed once from
    /// the saved login (which may have been replaced by `spc login` meanwhile); only a session
    /// rejected again within [`RENEW_INTERVAL`] or a failed renewal ends the daemon.
    async fn watch(&mut self) -> anyhow::Result<()> {
        let mut renewed: Option<Instant> = None;
        loop {
            let Err(error) = self.follow().await;
            if !is_session_rejected(&error)
                || renewed.is_some_and(|at| at.elapsed() < RENEW_INTERVAL)
            {
                return Err(error);
            }
            log(&format!("{error:#}; signing in again"));
            if let Err(renew) = self.renew().await {
                log(&format!("could not sign in again: {renew:#}"));
                return Err(error);
            }
            renewed = Some(Instant::now());
            log("signed in again");
        }
    }

    /// Replaces the client with one built from the saved login, for the same user.
    async fn renew(&mut self) -> anyhow::Result<()> {
        let profile = KeyringCredentialStore::load().context("no saved login")?;
        let (client, _, user_sys_id) = sign_in(&profile).await?;
        if user_sys_id != self.user_sys_id {
            bail!("the saved login belongs to another user; restart `spc daemon`");
        }
        self.client = client;
        self.refresh(&self.config.kinds.clone()).await
    }

    async fn follow(&self) -> anyhow::Result<Infallible> {
        let interval = Duration::from_secs(self.config.poll_interval);
        if self.config.transport == Transport::Poll {
            loop {
                tokio::time::sleep(interval).await;
                self.refresh(&self.config.kinds.clone()).await?;
            }
        }
        let mut retry = Duration::from_secs(5);
        loop {
            let Err(error) = self.listen().await;
            if is_session_rejected(&error) {
                return Err(error);
            }
            log(&format!("message bus unavailable: {error:#}"));
            if self.config.transport == Transport::Auto {
                log(&format!(
                    "polling every {}s until the message bus is back",
                    interval.as_secs()
                ));
                let until = Instant::now() + retry.max(interval);
                while Instant::now() < until {
                    tokio::time::sleep(interval).await;
                    self.refresh(&self.config.kinds.clone()).await?;
                }
            } else {
                log(&format!("reconnecting in {}s", retry.as_secs()));
                tokio::time::sleep(retry).await;
            }
            retry = (retry * 2).min(MAX_RETRY);
        }
    }

    /// Follows the message bus until it fails.
    async fn listen(&self) -> anyhow::Result<Infallible> {
        let all = self.config.kinds.clone();
        let channels = record_channels(&all, &self.watch_query());
        let mut bus = Bus::connect(&self.client, channels).await?;
        log("connected to the message bus");
        // Changes made while disconnected.
        let mut synced = Instant::now();
        self.refresh(&all).await?;
        loop {
            let changes = bus.next().await?;
            let kinds: Vec<TicketKind> = all
                .iter()
                .copied()
                .filter(|kind| changes.iter().any(|change| change.kind == Some(*kind)))
                .collect();
            if synced.elapsed() >= BUS_RESYNC {
                synced = Instant::now();
                self.refresh(&all).await?;
            } else if !kinds.is_empty() {
                tokio::time::sleep(DEBOUNCE).await;
                self.refresh(&kinds).await?;
            }
        }
    }

    /// Reloads the kinds and notifies about changes. Only a rejected session is an error;
    /// other failures are logged and retried on the next refresh.
    async fn refresh(&self, kinds: &[TicketKind]) -> anyhow::Result<()> {
        for &kind in kinds {
            let tickets = match self
                .client
                .watched(
                    kind,
                    &self.groups,
                    &self.user_sys_id,
                    self.config.notify.watched,
                    WATCH_LIMIT,
                )
                .await
            {
                Ok(tickets) => tickets,
                Err(error) if is_session_rejected(&error) => {
                    return Err(error.context(format!("could not load {}", kind.plural())));
                }
                Err(error) => {
                    log(&format!("could not load {}: {error:#}", kind.plural()));
                    continue;
                }
            };
            let notifications = self.watcher.borrow_mut().update(kind, &tickets);
            for notification in notifications {
                let summary = notifier::summary(&notification);
                log(&format!("{summary}: {}", notification.short_description));
                if let Err(error) = notifier::show(summary, notifier::body(&notification)).await {
                    log(&format!("warning: {error:#}"));
                }
            }
        }
        Ok(())
    }
}

/// Same scope as the REST loads: active tickets assigned to the user or their groups, and
/// optionally those the user watches.
fn watch_query(user_sys_id: &str, groups: &[String], watched: bool) -> String {
    format!(
        "active=true^{}",
        assignee_clause(
            user_sys_id,
            groups,
            true,
            if watched { &WATCHER_FIELDS } else { &[] }
        )
    )
}

fn record_channels(kinds: &[TicketKind], task_query: &str) -> Vec<String> {
    let mut channels = vec![amb::record_channel(WATCHED_TABLE, task_query)];
    if kinds.contains(&TicketKind::Outage) {
        channels.push(amb::record_channel(
            TicketKind::Outage.table(),
            OUTAGE_ACTIVE_QUERY,
        ));
    }
    channels
}

fn log(message: &str) {
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    eprintln!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {message}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outage_record_watcher_is_subscribed_separately() {
        let outage = TicketKind::Outage;
        let channels = record_channels(&[TicketKind::Incident, outage], "active=true");

        assert_eq!(channels.len(), 2);
        assert_eq!(
            channels[1],
            "/rw/default/cmdb_ci_outage/ZW5kPj1qYXZhc2NyaXB0OmdzLm5vd0RhdGVUaW1lKCleT1JlbmRJU0VNUFRZ"
        );
        assert_eq!(
            record_channels(&[TicketKind::Incident], "active=true").len(),
            1
        );
    }

    #[test]
    fn watch_query_covers_user_and_groups() {
        assert_eq!(watch_query("u", &[], false), "active=true^assigned_to=u");
        assert_eq!(
            watch_query("u", &["a".into(), "b".into()], false),
            "active=true^assigned_to=u^ORassignment_groupINa,b"
        );
        assert_eq!(
            watch_query("u", &["a".into()], true),
            "active=true^assigned_to=u^ORassignment_groupINa^ORwatch_listLIKEu^ORwork_notes_listLIKEu"
        );
    }

    #[test]
    fn detects_rejected_sessions_through_context() {
        let error = anyhow::Error::from(crate::client::SessionRejected {
            status: reqwest::StatusCode::UNAUTHORIZED,
            path: "/api/now/v2/table/incident".into(),
        })
        .context("could not load incidents");
        assert!(is_session_rejected(&error));
        assert!(!is_session_rejected(&anyhow::anyhow!(
            "session was rejected"
        )));
    }
}
