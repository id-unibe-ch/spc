//! Personal calendar reminders for writable tickets.

use std::{fs, path::PathBuf};

use anyhow::{Context, bail};
use jiff::{Timestamp, civil::DateTime, tz::TimeZone};

use crate::{change, ticket::TicketKind};

pub struct Reminder {
    start: Timestamp,
    pub local_time: String,
    title: String,
    description: String,
    pub work_note: String,
}

impl Reminder {
    pub fn new(
        kind: TicketKind,
        number: &str,
        short_description: &str,
        input: &str,
    ) -> anyhow::Result<Self> {
        let utc = change::parse_local_time(input)?;
        let civil: DateTime = utc
            .replacen(' ', "T", 1)
            .parse()
            .context("invalid reminder time")?;
        let start = civil
            .to_zoned_datetime(TimeZone::UTC)
            .context("invalid UTC reminder time")?
            .timestamp();
        if start <= Timestamp::now() {
            bail!("the reminder must be in the future");
        }
        let local_time = change::local_display(&utc);
        let title = if short_description.trim().is_empty() {
            number.to_owned()
        } else {
            format!("{number} — {}", short_description.trim())
        };
        Ok(Self {
            start,
            work_note: format!(
                "Personal calendar reminder requested for {local_time} (local time) for {} {number}.",
                kind.noun()
            ),
            local_time,
            title,
            description: format!("{} {number}", kind.noun()),
        })
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn write_ics(&self) -> anyhow::Result<PathBuf> {
        if self.start <= Timestamp::now() {
            bail!("the reminder must still be in the future");
        }
        let dir = tempfile::Builder::new()
            .prefix("spc-reminder-")
            .tempdir()
            .context("failed to create private reminder directory")?;
        let uid = format!(
            "{}-{}@spc",
            self.start.as_second(),
            dir.path()
                .file_name()
                .context("reminder directory has no name")?
                .to_string_lossy()
        );
        let path = dir.path().join("reminder.ics");
        let contents = self.ics(&uid, Timestamp::now())?;
        fs::write(&path, contents)
            .with_context(|| format!("failed to write {}", path.display()))?;
        let _ = dir.keep();
        Ok(path)
    }

    fn ics(&self, uid: &str, created: Timestamp) -> anyhow::Result<String> {
        let end = Timestamp::from_second(self.start.as_second() + 30 * 60)
            .context("reminder end is beyond the supported calendar range")?;
        let lines = [
            "BEGIN:VCALENDAR".to_owned(),
            "VERSION:2.0".to_owned(),
            "PRODID:-//spc//Personal reminders//EN".to_owned(),
            "BEGIN:VEVENT".to_owned(),
            format!("UID:{uid}"),
            format!("DTSTAMP:{}", ical_time(created)),
            format!("DTSTART:{}", ical_time(self.start)),
            format!("DTEND:{}", ical_time(end)),
            format!("SUMMARY:{}", escape_text(&self.title)),
            format!("DESCRIPTION:{}", escape_text(&self.description)),
            "BEGIN:VALARM".to_owned(),
            "ACTION:DISPLAY".to_owned(),
            "TRIGGER:PT0S".to_owned(),
            format!("DESCRIPTION:{}", escape_text(&self.title)),
            "END:VALARM".to_owned(),
            "END:VEVENT".to_owned(),
            "END:VCALENDAR".to_owned(),
        ];
        let mut output = String::new();
        for line in lines {
            fold_line(&line, &mut output);
        }
        Ok(output)
    }
}

fn ical_time(time: Timestamp) -> String {
    time.strftime("%Y%m%dT%H%M%SZ").to_string()
}

fn escape_text(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\\n")
        .replace(';', "\\;")
        .replace(',', "\\,")
}

fn fold_line(line: &str, output: &mut String) {
    let mut width = 0;
    for ch in line.chars() {
        if width + ch.len_utf8() > 75 {
            output.push_str("\r\n ");
            width = 1;
        }
        output.push(ch);
        width += ch.len_utf8();
    }
    output.push_str("\r\n");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_escapes_text_folds_lines_and_has_utc_alarm() {
        let reminder = Reminder {
            start: Timestamp::from_second(1_767_942_000).unwrap(),
            local_time: "2026-01-09 10:00".into(),
            title: format!("INC1 — a,b;c\\d\n{}", "é".repeat(90)),
            description: "incident INC1".into(),
            work_note: String::new(),
        };
        let ics = reminder.ics("unique@spc", reminder.start).unwrap();
        assert!(ics.contains("SUMMARY:INC1 — a\\,b\\;c\\\\d\\n"));
        assert!(ics.contains("TRIGGER:PT0S\r\n"));
        assert!(ics.contains("DTSTART:20260109T070000Z\r\n"));
        assert!(ics.contains("DTEND:20260109T073000Z\r\n"));
        assert!(ics.contains("UID:unique@spc\r\n"));
        assert!(ics.ends_with("END:VCALENDAR\r\n"));
        assert!(ics.split("\r\n").all(|line| line.len() <= 75));
    }

    #[test]
    fn rejects_past_and_invalid_times() {
        assert!(Reminder::new(TicketKind::Incident, "INC1", "", "2000-01-01 10:00").is_err());
        assert!(Reminder::new(TicketKind::Incident, "INC1", "", "not a time").is_err());
    }
}
