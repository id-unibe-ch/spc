//! Minimal client for ServiceNow's Asynchronous Message Bus (AMB): CometD/Bayeux 1.0 over the
//! long-polling transport, as used by the portal's record watchers. It only sends meta messages
//! (handshake, subscribe, connect, disconnect); nothing is published.

use std::time::Duration;

use anyhow::{Context, bail};
use base64::Engine;
use serde_json::{Value, json};

use crate::client::ServiceNowClient;
use crate::ticket::TicketKind;

const LOGGED_IN: &str = "session.logged.in";
const SESSION_STATUS: &str = "glide.session.status";

/// Sends Bayeux message batches and binds the client to the glide session.
// Only implemented and awaited within spc-core, so `Send` bounds are not needed.
#[allow(async_fn_in_trait)]
pub trait Transport {
    async fn exchange(&self, messages: &Value) -> anyhow::Result<Vec<Value>>;
    async fn session_setup(&self, client_id: &str) -> anyhow::Result<String>;
}

impl Transport for ServiceNowClient {
    async fn exchange(&self, messages: &Value) -> anyhow::Result<Vec<Value>> {
        self.amb_exchange(messages).await
    }

    async fn session_setup(&self, client_id: &str) -> anyhow::Result<String> {
        self.amb_session_setup(client_id).await
    }
}

/// Record watcher channel for `query` on `table`, encoded like the portal's
/// `amb.getChannelRW`: base64 with `=` replaced by `-`. A channel on a base table (e.g. `task`)
/// also receives changes of records in extending tables.
pub fn record_channel(table: &str, query: &str) -> String {
    let filter = base64::engine::general_purpose::STANDARD
        .encode(query)
        .replace('=', "-");
    format!("/rw/default/{table}/{filter}")
}

/// A record watcher message: `data.metadata` names the table and record (`display_value` is the
/// number), plus `operation` and the changed fields.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordChange {
    /// `None` for tables `spc` does not know (or a message without metadata).
    pub kind: Option<TicketKind>,
    pub number: String,
}

pub struct Bus<'a, T: Transport> {
    transport: &'a T,
    channels: Vec<String>,
    client_id: String,
    next_id: u64,
}

impl<'a, T: Transport> Bus<'a, T> {
    /// Handshakes, binds the session, and subscribes to every channel.
    pub async fn connect(transport: &'a T, channels: Vec<String>) -> anyhow::Result<Self> {
        let mut bus = Self {
            transport,
            channels,
            client_id: String::new(),
            next_id: 0,
        };
        bus.handshake().await?;
        Ok(bus)
    }

    async fn handshake(&mut self) -> anyhow::Result<()> {
        let id = self.id();
        let replies = self
            .transport
            .exchange(&json!([{
                "id": id,
                "version": "1.0",
                "minimumVersion": "1.0",
                "channel": "/meta/handshake",
                "supportedConnectionTypes": ["long-polling"],
                "advice": {"timeout": 30000, "interval": 0},
            }]))
            .await?;
        let reply = meta_reply(&replies, "/meta/handshake")?;
        self.client_id = reply["clientId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .context("message bus handshake returned no client id")?
            .to_owned();

        let status = self.transport.session_setup(&self.client_id).await?;
        if status != LOGGED_IN {
            bail!("message bus session is not logged in ({status}); run `spc login` again");
        }

        let mut subscriptions = Vec::new();
        for channel in self.channels.clone() {
            let id = self.id();
            subscriptions.push(json!({
                "id": id,
                "channel": "/meta/subscribe",
                "subscription": channel,
                "clientId": self.client_id,
            }));
        }
        let replies = self
            .transport
            .exchange(&Value::Array(subscriptions))
            .await?;
        for channel in &self.channels {
            let reply = replies
                .iter()
                .find(|reply| {
                    reply["channel"] == "/meta/subscribe" && reply["subscription"] == *channel
                })
                .with_context(|| format!("no subscription reply for {channel}"))?;
            if reply["successful"] != true {
                bail!(
                    "message bus refused subscription {channel}: {}",
                    error_text(reply)
                );
            }
        }
        Ok(())
    }

    /// Waits (long poll) for the next batch and returns the changed records; empty when the poll
    /// timed out. Re-handshakes when the server asks for it.
    pub async fn next(&mut self) -> anyhow::Result<Vec<RecordChange>> {
        let id = self.id();
        let replies = self
            .transport
            .exchange(&json!([{
                "id": id,
                "channel": "/meta/connect",
                "connectionType": "long-polling",
                "clientId": self.client_id,
            }]))
            .await?;
        let changes = replies
            .iter()
            .filter(|message| {
                message["channel"]
                    .as_str()
                    .is_some_and(|channel| self.channels.iter().any(|known| known == channel))
            })
            .map(|message| {
                let metadata = &message["data"]["metadata"];
                RecordChange {
                    kind: metadata["table_name"]
                        .as_str()
                        .and_then(TicketKind::from_table),
                    number: metadata["display_value"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                }
            })
            .collect();

        let connect = replies
            .iter()
            .find(|reply| reply["channel"] == "/meta/connect")
            .context("message bus sent no connect reply")?;
        if let Some(status) = connect["ext"][SESSION_STATUS].as_str()
            && status != LOGGED_IN
        {
            bail!("message bus session ended ({status}); run `spc login` again");
        }
        if connect["successful"] != true {
            match connect["advice"]["reconnect"].as_str() {
                Some("none") => bail!("message bus closed the connection: {}", error_text(connect)),
                Some("retry") => {
                    let interval = connect["advice"]["interval"].as_u64().unwrap_or(0);
                    tokio::time::sleep(Duration::from_millis(interval)).await;
                }
                _ => self.handshake().await?,
            }
        }
        Ok(changes)
    }

    fn id(&mut self) -> String {
        self.next_id += 1;
        self.next_id.to_string()
    }
}

fn meta_reply<'v>(replies: &'v [Value], channel: &str) -> anyhow::Result<&'v Value> {
    let reply = replies
        .iter()
        .find(|reply| reply["channel"] == channel)
        .with_context(|| format!("message bus sent no {channel} reply"))?;
    if reply["successful"] != true {
        bail!("message bus {channel} failed: {}", error_text(reply));
    }
    Ok(reply)
}

fn error_text(reply: &Value) -> String {
    reply["error"]
        .as_str()
        .unwrap_or("no reason given")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use super::*;

    #[derive(Default)]
    struct Fake {
        replies: RefCell<VecDeque<Vec<Value>>>,
        sent: RefCell<Vec<Value>>,
        status: String,
    }

    impl Fake {
        fn new(replies: Vec<Vec<Value>>) -> Self {
            Self {
                replies: RefCell::new(replies.into()),
                status: LOGGED_IN.into(),
                ..Self::default()
            }
        }
    }

    impl Transport for Fake {
        async fn exchange(&self, messages: &Value) -> anyhow::Result<Vec<Value>> {
            self.sent.borrow_mut().push(messages.clone());
            self.replies
                .borrow_mut()
                .pop_front()
                .context("unexpected request")
        }

        async fn session_setup(&self, _client_id: &str) -> anyhow::Result<String> {
            Ok(self.status.clone())
        }
    }

    fn handshake(client_id: &str) -> Vec<Value> {
        vec![json!({"channel": "/meta/handshake", "successful": true, "clientId": client_id})]
    }

    fn subscribed(channel: &str) -> Vec<Value> {
        vec![json!({"channel": "/meta/subscribe", "successful": true, "subscription": channel})]
    }

    #[test]
    fn encodes_record_channels_like_the_portal() {
        assert_eq!(
            record_channel("task", "active=true"),
            "/rw/default/task/YWN0aXZlPXRydWU-"
        );
    }

    #[tokio::test]
    async fn subscribes_and_reports_channels_with_messages() {
        let channel = record_channel("task", "active=true");
        let fake = Fake::new(vec![
            handshake("c1"),
            subscribed(&channel),
            vec![
                json!({"channel": channel, "data": {"metadata": {
                    "operation": "update", "table_name": "incident",
                    "display_value": "INC0489377", "changes": ["work_notes"]}}}),
                json!({"channel": channel, "data": {"metadata": {"table_name": "sc_req_item"}}}),
                json!({"channel": "/other", "data": {}}),
                json!({"channel": "/meta/connect", "successful": true,
                       "ext": {SESSION_STATUS: LOGGED_IN}}),
            ],
            vec![json!({"channel": "/meta/connect", "successful": true})],
        ]);
        let mut bus = Bus::connect(&fake, vec![channel.clone()]).await.unwrap();
        assert_eq!(
            bus.next().await.unwrap(),
            vec![
                RecordChange {
                    kind: Some(TicketKind::Incident),
                    number: "INC0489377".into()
                },
                RecordChange {
                    kind: None,
                    number: String::new()
                },
            ]
        );
        assert!(bus.next().await.unwrap().is_empty());
        let sent = fake.sent.borrow();
        assert_eq!(sent[1][0]["subscription"], channel);
        assert_eq!(sent[2][0]["clientId"], "c1");
        assert_eq!(sent[2][0]["connectionType"], "long-polling");
    }

    #[tokio::test]
    async fn rehandshakes_when_advised() {
        let channel = record_channel("task", "active=true");
        let fake = Fake::new(vec![
            handshake("c1"),
            subscribed(&channel),
            vec![json!({"channel": "/meta/connect", "successful": false,
                        "error": "402::Unknown client", "advice": {"reconnect": "handshake"}})],
            handshake("c2"),
            subscribed(&channel),
            vec![json!({"channel": "/meta/connect", "successful": true})],
        ]);
        let mut bus = Bus::connect(&fake, vec![channel]).await.unwrap();
        assert!(bus.next().await.unwrap().is_empty());
        bus.next().await.unwrap();
        assert_eq!(fake.sent.borrow()[5][0]["clientId"], "c2");
    }

    #[tokio::test]
    async fn fails_on_refused_subscription_or_ended_session() {
        let channel = record_channel("task", "active=true");
        let refused = Fake::new(vec![
            handshake("c1"),
            vec![json!({"channel": "/meta/subscribe", "successful": false,
                        "subscription": channel, "error": "403::denied"})],
        ]);
        let error = Bus::connect(&refused, vec![channel.clone()])
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("403::denied"));

        let ended = Fake::new(vec![
            handshake("c1"),
            subscribed(&channel),
            vec![json!({"channel": "/meta/connect", "successful": true,
                        "ext": {SESSION_STATUS: "session.invalidated"}})],
        ]);
        let mut bus = Bus::connect(&ended, vec![channel]).await.unwrap();
        assert!(bus.next().await.is_err());

        let mut logged_out = Fake::new(vec![handshake("c1")]);
        logged_out.status = "session.invalidated".into();
        assert!(Bus::connect(&logged_out, Vec::new()).await.is_err());
    }
}
