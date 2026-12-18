//! [`Interaction`] for actions running as background tasks: every question is
//! sent to the UI loop, which answers through a oneshot channel.

use tokio::sync::{mpsc::UnboundedSender, oneshot};

use super::Message;
use crate::actions::Interaction;
use crate::editor::CommentStyle;

pub enum Prompt {
    Pick {
        prompt: String,
        labels: Vec<String>,
        default: usize,
        reply: oneshot::Sender<Option<usize>>,
    },
    Input {
        prompt: String,
        initial: String,
        reply: oneshot::Sender<Option<String>>,
    },
    Compose {
        initial: String,
        help: Vec<String>,
        style: CommentStyle,
        reply: oneshot::Sender<anyhow::Result<Option<String>>>,
    },
    Confirm {
        preview: String,
        prompt: String,
        reply: oneshot::Sender<bool>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Note {
    Info(String),
    Warning(String),
}

pub struct Bridge {
    tx: UnboundedSender<Message>,
    pub notes: Vec<Note>,
}

impl Bridge {
    pub fn new(tx: UnboundedSender<Message>) -> Self {
        Self {
            tx,
            notes: Vec::new(),
        }
    }

    async fn ask<T>(&self, prompt: Prompt, reply: oneshot::Receiver<T>) -> anyhow::Result<T> {
        self.tx
            .send(Message::Prompt(prompt))
            .map_err(|_| anyhow::anyhow!("the terminal UI has closed"))?;
        reply
            .await
            .map_err(|_| anyhow::anyhow!("the question was dismissed"))
    }
}

impl Interaction for Bridge {
    async fn pick(
        &mut self,
        prompt: &str,
        labels: Vec<String>,
        default: usize,
    ) -> anyhow::Result<Option<usize>> {
        let (reply, answer) = oneshot::channel();
        let prompt = Prompt::Pick {
            prompt: prompt.to_owned(),
            labels,
            default,
            reply,
        };
        self.ask(prompt, answer).await
    }

    async fn input(&mut self, prompt: &str, initial: &str) -> anyhow::Result<Option<String>> {
        let (reply, answer) = oneshot::channel();
        let prompt = Prompt::Input {
            prompt: prompt.to_owned(),
            initial: initial.to_owned(),
            reply,
        };
        self.ask(prompt, answer).await
    }

    async fn compose(
        &mut self,
        initial: &str,
        help: Vec<String>,
        style: CommentStyle,
    ) -> anyhow::Result<Option<String>> {
        let (reply, answer) = oneshot::channel();
        let prompt = Prompt::Compose {
            initial: initial.to_owned(),
            help,
            style,
            reply,
        };
        self.ask(prompt, answer).await?
    }

    async fn confirm(&mut self, preview: String, prompt: &str) -> anyhow::Result<bool> {
        let (reply, answer) = oneshot::channel();
        let prompt = Prompt::Confirm {
            preview,
            prompt: prompt.to_owned(),
            reply,
        };
        self.ask(prompt, answer).await
    }

    fn info(&mut self, text: String) {
        self.notes.push(Note::Info(text));
    }

    fn warn(&mut self, text: String) {
        self.notes.push(Note::Warning(text));
    }
}
