use std::process::Command;

use anyhow::{Context, bail};

const FALLBACK_EDITOR: &str = "vi";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommentStyle {
    Hash,
    Html,
}

/// Picks the editor like git: `$VISUAL`, then `$EDITOR`, then `vi`.
pub fn editor_command(visual: Option<String>, editor: Option<String>) -> String {
    [visual, editor]
        .into_iter()
        .flatten()
        .map(|command| command.trim().to_owned())
        .find(|command| !command.is_empty())
        .unwrap_or_else(|| FALLBACK_EDITOR.to_owned())
}

/// Editors known to accept `+N` to place the cursor on line N.
const LINE_ARG_EDITORS: &[&str] = &[
    "vi",
    "vim",
    "nvim",
    "nano",
    "emacs",
    "emacsclient",
    "micro",
    "kak",
    "hx",
    "helix",
];

/// Builds the editor buffer: help lines, a blank line, then the initial text.
/// Returns the buffer and the 1-based line where the text starts.
pub fn template(initial: &str, help: &[String], style: CommentStyle) -> (String, usize) {
    let mut text = String::new();
    for line in help {
        match style {
            CommentStyle::Hash if line.is_empty() => text.push_str("#\n"),
            CommentStyle::Hash => text.push_str(&format!("# {line}\n")),
            CommentStyle::Html => {
                text.push_str("<!-- spc: ");
                text.push_str(&line.replace("--", "- -"));
                text.push_str(" -->\n");
            }
        }
    }
    if !help.is_empty() {
        text.push('\n');
    }
    let line = text.lines().count() + 1;
    text.push_str(initial.trim_end());
    text.push('\n');
    (text, line)
}

/// Shell command opening `"$1"`, with the cursor on `line` when the editor supports it.
fn shell_command(editor: &str, line: usize) -> String {
    let program = editor
        .split_whitespace()
        .next()
        .and_then(|program| program.rsplit('/').next())
        .unwrap_or_default();
    if LINE_ARG_EDITORS.contains(&program) {
        format!("{editor} +{line} \"$1\"")
    } else {
        format!("{editor} \"$1\"")
    }
}

/// Drops help comments and surrounding blank lines; `None` if nothing remains.
fn strip_editor_comments(text: &str, style: CommentStyle) -> Option<String> {
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| match style {
            CommentStyle::Hash => !line.starts_with('#'),
            CommentStyle::Html => !(line.starts_with("<!-- spc: ") && line.ends_with(" -->")),
        })
        .map(str::trim_end)
        .collect();
    let text = lines.join("\n").trim_matches('\n').to_owned();
    (!text.trim().is_empty()).then_some(text)
}

/// Opens the user's editor on a template and returns the text without comment lines.
/// Returns `None` if the user left the message empty.
pub fn edit(initial: &str, help: &[String], style: CommentStyle) -> anyhow::Result<Option<String>> {
    let editor = editor_command(std::env::var("VISUAL").ok(), std::env::var("EDITOR").ok());
    edit_with(&editor, initial, help, style)
}

fn edit_with(
    editor: &str,
    initial: &str,
    help: &[String],
    style: CommentStyle,
) -> anyhow::Result<Option<String>> {
    let file = tempfile::Builder::new()
        .prefix("spc-")
        .suffix(".md")
        .tempfile()
        .context("failed to create a temporary file for the editor")?;
    let (text, line) = template(initial, help, style);
    std::fs::write(file.path(), text).context("failed to write the editor template")?;

    // Run through the shell so editors configured with arguments (e.g. `code --wait`) work.
    let status = Command::new("sh")
        .arg("-c")
        .arg(shell_command(editor, line))
        .arg("sh")
        .arg(file.path())
        .status()
        .with_context(|| format!("failed to start editor `{editor}`"))?;
    if !status.success() {
        bail!("editor `{editor}` exited with {status}; nothing was sent");
    }
    let text = std::fs::read_to_string(file.path()).context("failed to read the edited text")?;
    Ok(strip_editor_comments(&text, style))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_visual_then_editor_then_vi() {
        let some = |value: &str| Some(value.to_owned());
        assert_eq!(
            editor_command(some("code --wait"), some("nano")),
            "code --wait"
        );
        assert_eq!(editor_command(some(" "), some("nano")), "nano");
        assert_eq!(editor_command(None, None), "vi");
    }

    #[test]
    fn template_puts_help_above_text_and_reports_text_line() {
        let help = ["Work note for INC001".to_owned(), String::new()];
        let (text, line) = template("Moving incident to Desk\n", &help, CommentStyle::Hash);
        let (empty, empty_line) = template("", &help, CommentStyle::Hash);

        assert_eq!(
            text,
            "# Work note for INC001\n#\n\nMoving incident to Desk\n"
        );
        assert_eq!(line, 4);
        assert_eq!(text.lines().nth(line - 1), Some("Moving incident to Desk"));
        assert_eq!(
            strip_editor_comments(&text, CommentStyle::Hash).as_deref(),
            Some("Moving incident to Desk")
        );
        assert_eq!((empty.lines().count(), empty_line), (4, 4));
        assert_eq!(
            template("Hi", &[], CommentStyle::Hash),
            ("Hi\n".to_owned(), 1)
        );
    }

    #[test]
    fn passes_cursor_line_only_to_known_editors() {
        assert_eq!(shell_command("hx", 4), "hx +4 \"$1\"");
        assert_eq!(
            shell_command("/usr/bin/nvim -u NONE", 2),
            "/usr/bin/nvim -u NONE +2 \"$1\""
        );
        assert_eq!(shell_command("code --wait", 4), "code --wait \"$1\"");
    }

    #[test]
    fn strips_comments_and_keeps_inner_blank_lines() {
        assert_eq!(
            strip_editor_comments("\nfirst  \n\n second\n# help\n\n", CommentStyle::Hash)
                .as_deref(),
            Some("first\n\n second")
        );
        assert_eq!(
            strip_editor_comments("\n  \n# only help\n", CommentStyle::Hash),
            None
        );
        assert_eq!(
            strip_editor_comments(&template("", &[], CommentStyle::Hash).0, CommentStyle::Hash),
            None
        );
    }

    #[test]
    fn markdown_help_uses_html_comments_and_preserves_headings() {
        let help = [
            "New incident: a --> b".to_owned(),
            "Write Markdown".to_owned(),
        ];
        let (text, line) = template("# Heading\n\nBody", &help, CommentStyle::Html);
        assert_eq!(
            text,
            "<!-- spc: New incident: a - -> b -->\n<!-- spc: Write Markdown -->\n\n# Heading\n\nBody\n"
        );
        assert_eq!(line, 4);
        assert_eq!(
            strip_editor_comments(&text, CommentStyle::Html).as_deref(),
            Some("# Heading\n\nBody")
        );
        assert_eq!(
            strip_editor_comments("<!-- spc: Help -->\n", CommentStyle::Html),
            None
        );
        assert_eq!(
            strip_editor_comments("<!-- own note -->\n# Heading\n", CommentStyle::Html).as_deref(),
            Some("<!-- own note -->\n# Heading")
        );
    }

    #[test]
    fn runs_editor_command_on_template_file() {
        let help = ["help".to_owned()];

        let edited = edit_with(
            "printf 'typed\\n# note\\n' >>",
            "initial",
            &help,
            CommentStyle::Hash,
        )
        .unwrap();
        let untouched = edit_with("true", "", &help, CommentStyle::Hash).unwrap();
        let failed = edit_with("false", "initial", &help, CommentStyle::Hash).unwrap_err();

        assert_eq!(edited.as_deref(), Some("initial\ntyped"));
        assert_eq!(untouched, None);
        assert!(failed.to_string().contains("nothing was sent"), "{failed}");

        let markdown = edit_with("true", "# Heading", &help, CommentStyle::Html).unwrap();
        assert_eq!(markdown.as_deref(), Some("# Heading"));
    }
}
