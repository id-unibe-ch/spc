use std::process::Command;

use anyhow::{Context, bail};

#[cfg(not(windows))]
const FALLBACK_EDITOR: &str = "vi";
#[cfg(windows)]
const FALLBACK_EDITOR: &str = "notepad";

/// Picks the editor like git: `$VISUAL`, then `$EDITOR`, then `vi` (`notepad` on Windows).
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

/// Delimits the frontmatter block that carries help and ticket context.
const DELIMITER: &str = "---";

/// Help and context shown in a frontmatter block above the text; never sent.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Header {
    entries: Vec<(String, String)>,
}

impl Header {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `key: value`; multi-line values become an indented block. Empty values are skipped.
    pub fn entry(mut self, key: &str, value: impl Into<String>) -> Self {
        self.push(key, value);
        self
    }

    pub fn push(&mut self, key: &str, value: impl Into<String>) {
        let value = value.into();
        if !value.trim().is_empty() {
            self.entries.push((key.to_owned(), value));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The `key: value` entries in insertion order.
    pub fn entries(&self) -> &[(String, String)] {
        &self.entries
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    /// Every line is either `key: …` or indented, so none can equal the delimiter.
    fn render(&self) -> String {
        let mut text = String::new();
        for (key, value) in &self.entries {
            let key: String = key
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_lowercase()
                    } else {
                        '_'
                    }
                })
                .collect();
            let value = value.trim_end();
            if value.contains('\n') {
                text.push_str(&format!("{key}: |\n"));
                for line in value.lines() {
                    let line = line.trim_end();
                    if line.is_empty() {
                        text.push('\n');
                    } else {
                        text.push_str(&format!("  {line}\n"));
                    }
                }
            } else {
                text.push_str(&format!("{key}: {}\n", value.trim()));
            }
        }
        text
    }
}

/// Builds the editor buffer: the frontmatter, a blank line, then the initial text.
/// Returns the buffer and the 1-based line where the text starts.
pub fn template(initial: &str, header: &Header) -> (String, usize) {
    let mut text = String::new();
    if !header.is_empty() {
        text.push_str(DELIMITER);
        text.push('\n');
        text.push_str(&header.render());
        text.push_str(DELIMITER);
        text.push_str("\n\n");
    }
    let line = text.lines().count() + 1;
    text.push_str(initial.trim_end());
    text.push('\n');
    (text, line)
}

/// Shell command opening `file` (`"$1"` for `sh`, a quoted path for `cmd`), with the
/// cursor on `line` when the editor supports it.
fn shell_command(editor: &str, line: usize, file: &str) -> String {
    let program = editor
        .split_whitespace()
        .next()
        .and_then(|program| program.rsplit(['/', '\\']).next())
        .unwrap_or_default();
    let program = program
        .strip_suffix(".exe")
        .or_else(|| program.strip_suffix(".EXE"))
        .unwrap_or(program);
    if LINE_ARG_EDITORS.contains(&program) {
        format!("{editor} +{line} {file}")
    } else {
        format!("{editor} {file}")
    }
}

/// Runs the editor through the platform shell so editors configured with arguments
/// (e.g. `code --wait`) work.
#[cfg(not(windows))]
fn editor_process(editor: &str, line: usize, path: &std::path::Path) -> Command {
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(shell_command(editor, line, "\"$1\""))
        .arg("sh")
        .arg(path);
    command
}

#[cfg(windows)]
fn editor_process(editor: &str, line: usize, path: &std::path::Path) -> Command {
    use std::os::windows::process::CommandExt;

    // `/S` makes cmd strip only the outer quotes and run the rest verbatim. Windows paths
    // cannot contain `"`, so quoting the temporary file is enough.
    let file = format!("\"{}\"", path.display());
    let mut command = Command::new("cmd");
    command.raw_arg(format!(
        "/D /S /C \"{}\"",
        shell_command(editor, line, &file)
    ));
    command
}

/// Drops a leading frontmatter block and surrounding blank lines; `None` if nothing remains.
/// Without a closing delimiter everything counts as frontmatter, so the action aborts.
fn strip_frontmatter(text: &str) -> Option<String> {
    let mut lines = text.lines().map(|line| line.trim_end());
    let body: Vec<&str> = match text.lines().next().map(str::trim_end) {
        Some(DELIMITER) => {
            lines.next();
            if !lines.any(|line| line == DELIMITER) {
                return None;
            }
            lines.collect()
        }
        _ => lines.collect(),
    };
    let text = body.join("\n").trim_matches('\n').to_owned();
    (!text.trim().is_empty()).then_some(text)
}

/// Opens the user's editor on a template and returns the text without the frontmatter.
/// Returns `None` if the user left the message empty.
pub fn edit(initial: &str, header: &Header) -> anyhow::Result<Option<String>> {
    let editor = editor_command(std::env::var("VISUAL").ok(), std::env::var("EDITOR").ok());
    edit_with(&editor, initial, header)
}

/// Requires the original frontmatter boundary to remain in place.
pub fn edit_with_required_header(initial: &str, header: &Header) -> anyhow::Result<Option<String>> {
    let editor = editor_command(std::env::var("VISUAL").ok(), std::env::var("EDITOR").ok());
    edit_inner(&editor, initial, header, true)
}

fn edit_with(editor: &str, initial: &str, header: &Header) -> anyhow::Result<Option<String>> {
    edit_inner(editor, initial, header, false)
}

fn edit_inner(
    editor: &str,
    initial: &str,
    header: &Header,
    require_header: bool,
) -> anyhow::Result<Option<String>> {
    let file = tempfile::Builder::new()
        .prefix("spc-")
        .suffix(".md")
        .tempfile()
        .context("failed to create a temporary file for the editor")?
        // Close the handle (the file is still removed on drop): Windows denies other
        // processes, i.e. the editor, write access while it is open.
        .into_temp_path();
    let (text, line) = template(initial, header);
    std::fs::write(&file, text).context("failed to write the editor template")?;

    let status = editor_process(editor, line, &file)
        .status()
        .with_context(|| format!("failed to start editor `{editor}`"))?;
    if !status.success() {
        bail!("editor `{editor}` exited with {status}; nothing was sent");
    }
    let text = std::fs::read_to_string(&file).context("failed to read the edited text")?;
    if require_header && text.lines().next().map(str::trim_end) != Some(DELIMITER) {
        bail!("editor frontmatter was removed; nothing was sent");
    }
    Ok(strip_frontmatter(&text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_visual_then_editor_then_fallback() {
        let some = |value: &str| Some(value.to_owned());
        assert_eq!(
            editor_command(some("code --wait"), some("nano")),
            "code --wait"
        );
        assert_eq!(editor_command(some(" "), some("nano")), "nano");
        assert_eq!(editor_command(None, None), FALLBACK_EDITOR);
    }

    #[test]
    fn template_puts_frontmatter_above_text_and_reports_text_line() {
        let header = Header::new()
            .entry("spc", "Work note for INC001")
            .entry("timeline", "a · Tech · Work note\n  checked\n\n---");
        let (text, line) = template("Moving incident to Desk\n", &header);

        assert_eq!(
            text,
            "---\nspc: Work note for INC001\ntimeline: |\n  a · Tech · Work note\n    checked\n\n  ---\n---\n\nMoving incident to Desk\n"
        );
        assert_eq!(line, 10);
        assert_eq!(text.lines().nth(line - 1), Some("Moving incident to Desk"));
        assert_eq!(
            strip_frontmatter(&text).as_deref(),
            Some("Moving incident to Desk")
        );
        assert_eq!(template("", &header).1, 10);
        assert_eq!(template("Hi", &Header::new()), ("Hi\n".to_owned(), 1));
        assert!(Header::new().entry("empty", " ").is_empty());
    }

    #[test]
    fn passes_cursor_line_only_to_known_editors() {
        assert_eq!(shell_command("hx", 4, "\"$1\""), "hx +4 \"$1\"");
        assert_eq!(
            shell_command("/usr/bin/nvim -u NONE", 2, "\"$1\""),
            "/usr/bin/nvim -u NONE +2 \"$1\""
        );
        assert_eq!(
            shell_command(r"C:\Tools\nvim.exe", 3, r#""C:\t.md""#),
            r#"C:\Tools\nvim.exe +3 "C:\t.md""#
        );
        assert_eq!(
            shell_command("code --wait", 4, "\"$1\""),
            "code --wait \"$1\""
        );
    }

    #[test]
    fn strips_only_leading_frontmatter_and_keeps_markdown() {
        assert_eq!(
            strip_frontmatter("---\nhelp: x\n---\n\n# Heading\n\nfirst  \n---\nsecond\n\n")
                .as_deref(),
            Some("# Heading\n\nfirst\n---\nsecond")
        );
        assert_eq!(
            strip_frontmatter("# not a comment\n").as_deref(),
            Some("# not a comment")
        );
        assert_eq!(strip_frontmatter("---\nhelp: x\n---\n\n  \n"), None);
        assert_eq!(strip_frontmatter("---\nhelp: x\nunclosed text\n"), None);
        assert_eq!(strip_frontmatter(&template("", &Header::new()).0), None);
    }

    #[test]
    fn runs_editor_command_on_template_file() {
        let header = Header::new().entry("help", "help");
        #[cfg(not(windows))]
        let (append, succeed, fail) = ("printf '# typed\\n' >>", "true", "false");
        #[cfg(windows)]
        let (append, succeed, fail) = ("echo # typed>>", "rem", "exit 1");

        let edited = edit_with(append, "initial", &header).unwrap();
        let untouched = edit_with(succeed, "", &header).unwrap();
        let failed = edit_with(fail, "initial", &header).unwrap_err();

        assert_eq!(edited.as_deref(), Some("initial\n# typed"));
        assert_eq!(untouched, None);
        assert!(failed.to_string().contains("nothing was sent"), "{failed}");
    }

    #[cfg(not(windows))]
    #[test]
    fn required_header_rejects_removed_opening_boundary() {
        let header = Header::new().entry("private", "secret");
        let error = edit_inner(
            "printf 'private: secret\\n---\\n\\nTitle: Example\\n' >",
            "Title: Example",
            &header,
            true,
        )
        .unwrap_err();
        assert!(error.to_string().contains("frontmatter was removed"));
        let result = edit_inner("true", "Title: Example\n\nBody", &header, true).unwrap();
        assert_eq!(result.as_deref(), Some("Title: Example\n\nBody"));
    }
}
