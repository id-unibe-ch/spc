//! [`Interaction`] for action flows running as background tasks: every question becomes a
//! `prompt` event for the frontend, which answers through the `answer_prompt` command.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::anyhow;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::oneshot;

use spc_core::actions::Interaction;
use spc_core::editor::Header;

/// A question shown by the frontend.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Question {
    Pick {
        prompt: String,
        labels: Vec<String>,
        default: usize,
    },
    Input {
        prompt: String,
        initial: String,
    },
    Compose {
        initial: String,
        /// Frontmatter context (`editor::Header`) shown beside the editor.
        context: Vec<(String, String)>,
    },
    Confirm {
        preview: String,
        prompt: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PromptEvent {
    pub id: u64,
    #[serde(flatten)]
    pub question: Question,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "level", content = "text", rename_all = "camelCase")]
pub enum Note {
    Info(String),
    Warning(String),
}

/// Open questions by id; answering or dropping one resolves the waiting flow.
#[derive(Default)]
pub struct Prompts {
    next: AtomicU64,
    open: Mutex<HashMap<u64, oneshot::Sender<Option<Value>>>>,
}

impl Prompts {
    pub fn register(&self) -> (u64, oneshot::Receiver<Option<Value>>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, receiver) = oneshot::channel();
        self.lock().insert(id, sender);
        (id, receiver)
    }

    /// Delivers `answer` (`None` = cancelled); unknown ids were already answered.
    pub fn answer(&self, id: u64, answer: Option<Value>) -> bool {
        match self.lock().remove(&id) {
            Some(sender) => sender.send(answer).is_ok(),
            None => false,
        }
    }

    /// Cancels every open question, e.g. when the window reloads.
    pub fn cancel_all(&self) {
        for (_, sender) in self.lock().drain() {
            let _ = sender.send(None);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, oneshot::Sender<Option<Value>>>> {
        self.open
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Sends questions to the frontend.
pub trait Emit: Send + Sync {
    fn prompt(&self, event: PromptEvent) -> anyhow::Result<()>;
}

pub struct GuiBridge<'a, E: Emit> {
    prompts: &'a Prompts,
    emit: &'a E,
    pub notes: Vec<Note>,
}

impl<'a, E: Emit> GuiBridge<'a, E> {
    pub fn new(prompts: &'a Prompts, emit: &'a E) -> Self {
        Self {
            prompts,
            emit,
            notes: Vec::new(),
        }
    }

    async fn ask(&self, question: Question) -> anyhow::Result<Option<Value>> {
        let (id, answer) = self.prompts.register();
        if let Err(error) = self.emit.prompt(PromptEvent { id, question }) {
            self.prompts.answer(id, None);
            return Err(error.context("could not show the question"));
        }
        answer
            .await
            .map_err(|_| anyhow!("the question was dismissed"))
    }
}

impl<E: Emit> Interaction for GuiBridge<'_, E> {
    async fn pick(
        &mut self,
        prompt: &str,
        labels: Vec<String>,
        default: usize,
    ) -> anyhow::Result<Option<usize>> {
        let count = labels.len();
        let answer = self
            .ask(Question::Pick {
                prompt: prompt.to_owned(),
                labels,
                default,
            })
            .await?;
        Ok(answer
            .and_then(|value| value.as_u64())
            .and_then(|index| usize::try_from(index).ok())
            .filter(|index| *index < count))
    }

    async fn input(&mut self, prompt: &str, initial: &str) -> anyhow::Result<Option<String>> {
        let answer = self
            .ask(Question::Input {
                prompt: prompt.to_owned(),
                initial: initial.to_owned(),
            })
            .await?;
        Ok(answer.and_then(|value| value.as_str().map(str::to_owned)))
    }

    async fn compose(&mut self, initial: &str, header: Header) -> anyhow::Result<Option<String>> {
        let answer = self
            .ask(Question::Compose {
                initial: initial.to_owned(),
                context: header.entries().to_vec(),
            })
            .await?;
        // Like the external editor: an empty text (or cancelling) aborts.
        Ok(answer
            .as_ref()
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned))
    }

    async fn confirm(&mut self, preview: String, prompt: &str) -> anyhow::Result<bool> {
        let answer = self
            .ask(Question::Confirm {
                preview,
                prompt: prompt.to_owned(),
            })
            .await?;
        Ok(answer.and_then(|value| value.as_bool()).unwrap_or(false))
    }

    fn info(&mut self, text: String) {
        self.notes.push(Note::Info(text));
    }

    fn warn(&mut self, text: String) {
        self.notes.push(Note::Warning(text));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// Answers every question with a fixed value as soon as it is emitted.
    struct Auto {
        prompts: Arc<Prompts>,
        answer: Option<Value>,
        seen: Mutex<Vec<PromptEvent>>,
    }

    impl Emit for Auto {
        fn prompt(&self, event: PromptEvent) -> anyhow::Result<()> {
            let id = event.id;
            self.seen.lock().unwrap().push(event);
            self.prompts.answer(id, self.answer.clone());
            Ok(())
        }
    }

    fn auto(answer: Option<Value>) -> (Arc<Prompts>, Auto) {
        let prompts = Arc::new(Prompts::default());
        let emit = Auto {
            prompts: prompts.clone(),
            answer,
            seen: Mutex::new(Vec::new()),
        };
        (prompts, emit)
    }

    #[tokio::test]
    async fn pick_rejects_out_of_range_and_cancel() {
        let (prompts, emit) = auto(Some(Value::from(1)));
        let mut ui = GuiBridge::new(&prompts, &emit);
        let labels = vec!["a".to_owned(), "b".to_owned()];
        assert_eq!(ui.pick("Pick", labels.clone(), 0).await.unwrap(), Some(1));

        let (prompts, emit) = auto(Some(Value::from(5)));
        let mut ui = GuiBridge::new(&prompts, &emit);
        assert_eq!(ui.pick("Pick", labels.clone(), 0).await.unwrap(), None);

        let (prompts, emit) = auto(None);
        let mut ui = GuiBridge::new(&prompts, &emit);
        assert_eq!(ui.pick("Pick", labels, 0).await.unwrap(), None);
    }

    #[tokio::test]
    async fn compose_trims_sends_context_and_treats_blank_as_abort() {
        let (prompts, emit) = auto(Some(Value::from("  hello\n\n")));
        let mut ui = GuiBridge::new(&prompts, &emit);
        let header = Header::new().entry("spc", "Work note for INC1");
        assert_eq!(
            ui.compose("", header).await.unwrap().as_deref(),
            Some("hello")
        );
        assert_eq!(
            emit.seen.lock().unwrap()[0].question,
            Question::Compose {
                initial: String::new(),
                context: vec![("spc".to_owned(), "Work note for INC1".to_owned())],
            }
        );

        let (prompts, emit) = auto(Some(Value::from(" \n")));
        let mut ui = GuiBridge::new(&prompts, &emit);
        assert_eq!(ui.compose("", Header::new()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn confirm_needs_explicit_true() {
        for (answer, expected) in [
            (Some(Value::from(true)), true),
            (Some(Value::from("yes")), false),
            (None, false),
        ] {
            let (prompts, emit) = auto(answer);
            let mut ui = GuiBridge::new(&prompts, &emit);
            assert_eq!(ui.confirm("p".into(), "Send?").await.unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn cancel_all_resolves_open_questions_and_late_answers_are_ignored() {
        let prompts = Prompts::default();
        let (id, answer) = prompts.register();
        prompts.cancel_all();
        assert_eq!(answer.await.unwrap(), None);
        assert!(!prompts.answer(id, Some(Value::from(1))));
    }

    #[test]
    fn prompt_event_serializes_flat_with_type_tag() {
        let event = PromptEvent {
            id: 3,
            question: Question::Input {
                prompt: "Time".into(),
                initial: "now".into(),
            },
        };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            serde_json::json!({"id": 3, "type": "input", "prompt": "Time", "initial": "now"})
        );
    }
}
