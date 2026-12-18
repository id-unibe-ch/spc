use std::path::Path;

use anyhow::{Context, bail};
use ratatui::style::{Color, Modifier, Style};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Theme {
    pub(super) focused_border: Color,
    pub(super) unfocused_border: Color,
    pub(super) accent: Color,
    pub(super) disabled: Color,
    pub(super) warning: Color,
    pub(super) error: Color,
    pub(super) selection_foreground: Option<Color>,
    pub(super) selection_background: Option<Color>,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            focused_border: Color::Cyan,
            unfocused_border: Color::DarkGray,
            accent: Color::Cyan,
            disabled: Color::DarkGray,
            warning: Color::Yellow,
            error: Color::Red,
            selection_foreground: None,
            selection_background: None,
        }
    }
}

impl Theme {
    pub(super) fn load() -> anyhow::Result<Self> {
        let path = confy::get_configuration_file_path("spc", Some("config"))
            .context("could not resolve the TUI configuration path")?;
        Self::load_from_path(&path)
    }

    fn load_from_path(path: &Path) -> anyhow::Result<Self> {
        if !path
            .try_exists()
            .with_context(|| format!("could not check configuration file {}", path.display()))?
        {
            return Ok(Self::default());
        }

        let config: FileConfig = confy::load_path(path)
            .with_context(|| format!("could not load configuration file {}", path.display()))?;
        config.into_theme()
    }

    pub(super) fn selected_style(&self, focused: bool) -> Style {
        if self.selection_foreground.is_none() && self.selection_background.is_none() {
            return if focused {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default().bg(Color::DarkGray)
            };
        }

        let mut style = Style::default();
        if let Some(foreground) = self.selection_foreground {
            style = style.fg(foreground);
        }
        if let Some(background) = self.selection_background {
            style = style.bg(background);
        } else if !focused {
            style = style.bg(Color::DarkGray);
        }
        style
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct FileConfig {
    theme: ThemeOverrides,
}

impl FileConfig {
    fn into_theme(self) -> anyhow::Result<Theme> {
        let defaults = Theme::default();
        Ok(Theme {
            focused_border: parse_override(
                self.theme.focused_border,
                defaults.focused_border,
                "theme.focused_border",
            )?,
            unfocused_border: parse_override(
                self.theme.unfocused_border,
                defaults.unfocused_border,
                "theme.unfocused_border",
            )?,
            accent: parse_override(self.theme.accent, defaults.accent, "theme.accent")?,
            disabled: parse_override(self.theme.disabled, defaults.disabled, "theme.disabled")?,
            warning: parse_override(self.theme.warning, defaults.warning, "theme.warning")?,
            error: parse_override(self.theme.error, defaults.error, "theme.error")?,
            selection_foreground: parse_optional(
                self.theme.selection_foreground,
                "theme.selection_foreground",
            )?,
            selection_background: parse_optional(
                self.theme.selection_background,
                "theme.selection_background",
            )?,
        })
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct ThemeOverrides {
    focused_border: Option<String>,
    unfocused_border: Option<String>,
    accent: Option<String>,
    disabled: Option<String>,
    warning: Option<String>,
    error: Option<String>,
    selection_foreground: Option<String>,
    selection_background: Option<String>,
}

fn parse_override(value: Option<String>, default: Color, field: &str) -> anyhow::Result<Color> {
    value.map_or(Ok(default), |value| {
        parse_color(&value).with_context(|| format!("invalid color for {field}: {value:?}"))
    })
}

fn parse_optional(value: Option<String>, field: &str) -> anyhow::Result<Option<Color>> {
    value
        .map(|value| {
            parse_color(&value).with_context(|| format!("invalid color for {field}: {value:?}"))
        })
        .transpose()
}

fn parse_color(value: &str) -> anyhow::Result<Color> {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#') {
        if hex.len() != 6 {
            bail!("expected a six-digit #RRGGBB value");
        }
        let rgb = u32::from_str_radix(hex, 16).context("expected hexadecimal digits in #RRGGBB")?;
        return Ok(Color::Rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8));
    }

    let name = value.to_ascii_lowercase().replace(['_', '-', ' '], "");
    match name.as_str() {
        "reset" => Ok(Color::Reset),
        "black" => Ok(Color::Black),
        "red" => Ok(Color::Red),
        "green" => Ok(Color::Green),
        "yellow" => Ok(Color::Yellow),
        "blue" => Ok(Color::Blue),
        "magenta" => Ok(Color::Magenta),
        "cyan" => Ok(Color::Cyan),
        "gray" | "grey" => Ok(Color::Gray),
        "darkgray" | "darkgrey" => Ok(Color::DarkGray),
        "lightred" => Ok(Color::LightRed),
        "lightgreen" => Ok(Color::LightGreen),
        "lightyellow" => Ok(Color::LightYellow),
        "lightblue" => Ok(Color::LightBlue),
        "lightmagenta" => Ok(Color::LightMagenta),
        "lightcyan" => Ok(Color::LightCyan),
        "white" => Ok(Color::White),
        _ => bail!("expected a named terminal color or a six-digit #RRGGBB value"),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn missing_file_uses_defaults_without_creating_a_file() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");

        assert_eq!(Theme::load_from_path(&path).unwrap(), Theme::default());
        assert!(!path.exists());
    }

    #[test]
    fn loads_partial_overrides_with_named_and_hex_colors() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            r##"
                [theme]
                focused_border = "#f3a932"
                accent = "light_blue"
                selection_background = "dark-gray"
            "##,
        )
        .unwrap();

        let theme = Theme::load_from_path(&path).unwrap();
        assert_eq!(theme.focused_border, Color::Rgb(243, 169, 50));
        assert_eq!(theme.accent, Color::LightBlue);
        assert_eq!(theme.selection_background, Some(Color::DarkGray));
        assert_eq!(theme.warning, Theme::default().warning);
    }

    #[test]
    fn rejects_invalid_colors_and_malformed_toml() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[theme]\nfocused_border = \"not-a-color\"\n").unwrap();
        assert!(Theme::load_from_path(&path).is_err());

        fs::write(&path, "[theme\n").unwrap();
        assert!(Theme::load_from_path(&path).is_err());
    }
}
