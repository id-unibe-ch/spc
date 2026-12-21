//! Portal build check. ServiceNow reports no API or release version to non-admin users
//! (`glide.war`/`glide.buildtag` properties, plugin tables, and `stats.do` are ACL-protected),
//! so the build date the portal embeds in its pages (`var g_builddate = "MM-DD-YYYY_HHMM";`)
//! identifies the instance. spc only writes to builds it was tested against.

use std::sync::atomic::{AtomicBool, Ordering};

/// Portal builds spc was tested against; add a build only after verifying spc on it.
pub const SUPPORTED_BUILDS: &[&str] = &["11-03-2026_1626"];

const BUILD_MARKER: &str = "g_builddate";

static IGNORE_VERSION: AtomicBool = AtomicBool::new(false);

/// Set once from `--ignore-version`: unsupported builds are still reported but allow writes.
pub fn set_ignore_version(ignore: bool) {
    IGNORE_VERSION.store(ignore, Ordering::Relaxed);
}

pub fn ignore_version() -> bool {
    IGNORE_VERSION.load(Ordering::Relaxed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compatibility {
    Supported(String),
    Unsupported(String),
    /// The build could not be determined; the reason is shown to the user.
    Unknown(String),
}

impl Compatibility {
    pub fn from_build(build: String) -> Self {
        if SUPPORTED_BUILDS.contains(&build.as_str()) {
            Self::Supported(build)
        } else {
            Self::Unsupported(build)
        }
    }

    pub fn is_supported(&self) -> bool {
        matches!(self, Self::Supported(_))
    }

    pub fn build(&self) -> Option<&str> {
        match self {
            Self::Supported(build) | Self::Unsupported(build) => Some(build),
            Self::Unknown(_) => None,
        }
    }

    /// Why writes are refused; `None` for supported builds.
    pub fn problem(&self) -> Option<String> {
        let version = env!("CARGO_PKG_VERSION");
        match self {
            Self::Supported(_) => None,
            Self::Unsupported(build) => Some(format!(
                "portal build {build} is not supported by spc {version} (tested: {})",
                SUPPORTED_BUILDS.join(", ")
            )),
            Self::Unknown(reason) => {
                Some(format!("could not determine the portal build ({reason})"))
            }
        }
    }

    /// The error for refused writes, or the warning shown when `ignored`.
    pub fn message(&self, ignored: bool) -> Option<String> {
        let problem = self.problem()?;
        Some(if ignored {
            format!("{problem}; writes are allowed by --ignore-version")
        } else {
            format!("{problem}; writes are disabled (use --ignore-version to override)")
        })
    }
}

/// Extracts `g_builddate` from a portal page; `None` when it is missing or malformed.
pub fn parse_build_date(html: &str) -> Option<String> {
    let (_, rest) = html.split_once(BUILD_MARKER)?;
    let rest = rest.trim_start().strip_prefix('=')?.trim_start();
    let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let (value, _) = rest[1..].split_once(quote)?;
    is_build_date(value).then(|| value.to_owned())
}

/// `MM-DD-YYYY_HHMM`.
fn is_build_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 15
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            2 | 5 => *byte == b'-',
            10 => *byte == b'_',
            _ => byte.is_ascii_digit(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_build_date_from_portal_page() {
        let html =
            "<script>\n\t\tvar g_builddate = \"11-03-2026_1626\";\n\t\tvar g_tz = 'Europe/Zurich';";
        assert_eq!(parse_build_date(html).as_deref(), Some("11-03-2026_1626"));
        assert_eq!(
            parse_build_date("var g_builddate='01-02-2027_0930';").as_deref(),
            Some("01-02-2027_0930")
        );
    }

    #[test]
    fn rejects_missing_or_malformed_build_dates() {
        for html in [
            "<html></html>",
            "var g_builddate = \"\";",
            "var g_builddate = \"2026-11-03 16:26\";",
            "var g_builddate = \"11-03-2026_1626",
            "var g_builddate = 11-03-2026_1626;",
            "var g_builddate = \"11-03-2026_1626x\";",
        ] {
            assert_eq!(parse_build_date(html), None, "{html}");
        }
    }

    #[test]
    fn only_listed_builds_are_supported() {
        let supported = Compatibility::from_build(SUPPORTED_BUILDS[0].to_owned());
        assert!(supported.is_supported());
        assert_eq!(supported.message(false), None);

        let unsupported = Compatibility::from_build("01-01-2030_0000".to_owned());
        assert!(!unsupported.is_supported());
        let message = unsupported.message(false).unwrap();
        assert!(message.contains("01-01-2030_0000"), "{message}");
        assert!(message.contains("--ignore-version"), "{message}");
        assert!(unsupported.message(true).unwrap().contains("allowed"));

        let unknown = Compatibility::Unknown("no build marker".to_owned());
        assert_eq!(unknown.build(), None);
        assert!(unknown.message(false).unwrap().contains("no build marker"));
    }
}
