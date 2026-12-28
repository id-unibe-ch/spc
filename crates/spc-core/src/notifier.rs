//! Desktop notifications (D-Bus on Linux, Notification Center on macOS).

use anyhow::Context;

use crate::watch::Notification;

const APP_NAME: &str = "spc";

pub async fn show(summary: String, body: String) -> anyhow::Result<()> {
    tokio::task::spawn_blocking(move || {
        notify_rust::Notification::new()
            .appname(APP_NAME)
            .summary(&summary)
            .body(&body)
            .show()
            .map(|_| ())
    })
    .await
    .context("notification task failed")?
    .context("could not show a desktop notification")
}

pub fn summary(notification: &Notification) -> String {
    format!("{} · {}", notification.number, notification.event.label())
}

pub fn body(notification: &Notification) -> String {
    if notification.updated_by.is_empty() {
        notification.short_description.clone()
    } else {
        format!(
            "{}\n{} · last update by {}",
            notification.short_description,
            notification.kind.noun(),
            notification.updated_by
        )
    }
}
