use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::Deserialize;

use crate::client::ServiceNowClient;

const FALLBACK_NAME: &str = "attachment";
const MAX_FILE_NAME_CHARS: usize = 200;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct Attachment {
    pub sys_id: String,
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub content_type: String,
}

impl Attachment {
    pub fn display_name(&self) -> &str {
        let name = self.file_name.trim();
        if name.is_empty() { FALLBACK_NAME } else { name }
    }

    pub fn display_type(&self) -> &str {
        let content_type = self.content_type.trim();
        if content_type.is_empty() {
            "-"
        } else {
            content_type
        }
    }
}

pub fn safe_file_name(name: &str) -> String {
    let name = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim()
        .trim_end_matches([' ', '.']);
    let sanitized: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .take(MAX_FILE_NAME_CHARS)
        .collect();
    let sanitized = sanitized.trim().trim_end_matches([' ', '.']);
    if sanitized.is_empty() || matches!(sanitized, "." | "..") {
        FALLBACK_NAME.to_owned()
    } else if windows_reserved_name(sanitized) {
        format!("_{sanitized}")
    } else {
        sanitized.to_owned()
    }
}

fn windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    let bytes = stem.as_bytes();
    stem.eq_ignore_ascii_case("CON")
        || stem.eq_ignore_ascii_case("PRN")
        || stem.eq_ignore_ascii_case("AUX")
        || stem.eq_ignore_ascii_case("NUL")
        || (bytes.len() == 4
            && (bytes[..3].eq_ignore_ascii_case(b"COM") || bytes[..3].eq_ignore_ascii_case(b"LPT"))
            && matches!(bytes[3], b'1'..=b'9'))
}

pub fn default_download_path(attachment: &Attachment) -> anyhow::Result<PathBuf> {
    let directory = dirs::download_dir().context("could not determine the Downloads directory")?;
    Ok(directory.join(safe_file_name(attachment.display_name())))
}

fn write_new(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        && !parent.is_dir()
    {
        bail!("download directory does not exist: {}", parent.display());
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| {
            if path.exists() {
                format!("refusing to overwrite {}", path.display())
            } else {
                format!("failed to create {}", path.display())
            }
        })?;
    file.write_all(bytes)
        .with_context(|| format!("failed to write {}", path.display()))
}

pub async fn download(
    client: &ServiceNowClient,
    attachment: &Attachment,
    output: Option<&Path>,
) -> anyhow::Result<PathBuf> {
    let path = match output {
        Some(path) => path.to_owned(),
        None => default_download_path(attachment)?,
    };
    let download = client.attachment_file(&attachment.sys_id).await?;
    write_new(&path, &download.bytes)?;
    Ok(path)
}

pub async fn open(client: &ServiceNowClient, attachment: &Attachment) -> anyhow::Result<PathBuf> {
    let download = client.attachment_file(&attachment.sys_id).await?;
    let dir = tempfile::Builder::new()
        .prefix("spc-")
        .tempdir()
        .context("failed to create temporary directory")?
        .keep();
    let path = dir.join(safe_file_name(attachment.display_name()));
    fs::write(&path, download.bytes)
        .with_context(|| format!("failed to write {}", path.display()))?;
    open::that_detached(&path).with_context(|| format!("failed to open {}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attachment(name: &str) -> Attachment {
        Attachment {
            sys_id: "abc123".into(),
            file_name: name.into(),
            content_type: "text/plain".into(),
        }
    }

    #[test]
    fn sanitizes_attachment_file_names() {
        assert_eq!(safe_file_name("../report.txt"), "report.txt");
        assert_eq!(safe_file_name(r"..\report.txt"), "report.txt");
        assert_eq!(safe_file_name(" report.txt. "), "report.txt");
        assert_eq!(safe_file_name("bad\u{0}name.txt"), "bad_name.txt");
        assert_eq!(safe_file_name("bad:name?.txt"), "bad_name_.txt");
        assert_eq!(safe_file_name("CON.txt"), "_CON.txt");
        assert_eq!(safe_file_name("lpt9"), "_lpt9");
        assert_eq!(safe_file_name("../.."), FALLBACK_NAME);
        assert_eq!(safe_file_name(""), FALLBACK_NAME);
    }

    #[test]
    fn writes_new_files_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir
            .path()
            .join(safe_file_name(attachment("report.txt").display_name()));

        write_new(&path, b"first").unwrap();
        let error = write_new(&path, b"second").unwrap_err();

        assert_eq!(fs::read(&path).unwrap(), b"first");
        assert!(
            error.to_string().contains("refusing to overwrite"),
            "{error:#}"
        );
    }
}
