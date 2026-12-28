//! Inline images on terminals supporting the Kitty or iTerm graphics protocol.

use std::io::IsTerminal;

use anyhow::Context;
use spc_core::images::{MAX_RENDER_WIDTH, fit_cells};

/// Whether the terminal can display images through the Kitty or iTerm graphics protocol.
pub fn terminal_graphics_supported() -> bool {
    std::io::stdout().is_terminal()
        && std::io::stdin().is_terminal()
        && (viuer::get_kitty_support() != viuer::KittySupport::None || viuer::is_iterm_supported())
}

pub fn render_in_terminal(bytes: &[u8]) -> anyhow::Result<()> {
    let image = image::load_from_memory(bytes).context("failed to decode image")?;
    let (term_w, term_h) = viuer::terminal_size();
    let max_w = u32::from(term_w)
        .saturating_sub(2)
        .clamp(1, MAX_RENDER_WIDTH);
    let max_h = (u32::from(term_h) * 2 / 3).max(10);
    let (width, height) = fit_cells(image.width(), image.height(), max_w, max_h);
    let config = viuer::Config {
        absolute_offset: false,
        width: Some(width),
        height: Some(height),
        ..Default::default()
    };
    viuer::print(&image, &config).context("failed to display image")?;
    Ok(())
}
