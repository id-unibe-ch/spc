use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::{Context, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Url;
use scraper::{Html, Selector};
use serde::Deserialize;

use crate::activity::ActivityEntry;
use crate::client::{Download, ServiceNowClient};

const INLINE_NAME: &str = "Inline image";
const EMBEDDED_NAME: &str = "Embedded image";
const MAX_RENDER_WIDTH: u32 = 100;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageSource {
    Description,
    Attachment,
    /// Inline in a comment or work note and not otherwise listed.
    Journal,
}

impl ImageSource {
    pub fn label(self) -> &'static str {
        match self {
            ImageSource::Description => "description",
            ImageSource::Attachment => "attachment",
            ImageSource::Journal => "comment",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ImageLocation {
    /// A `sys_attachment` record on the service portal.
    Attachment(String),
    /// Any other http(s) URL.
    Url(Url),
    /// A `data:` URI embedded in the description.
    Data {
        content_type: String,
        bytes: Vec<u8>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImageRef {
    pub name: String,
    pub source: ImageSource,
    pub content_type: Option<String>,
    pub location: ImageLocation,
    /// Raw `src` attributes in the description that point at this image.
    srcs: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct Attachment {
    pub sys_id: String,
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub content_type: String,
}

/// Collects images referenced in the description HTML followed by image attachments that are
/// not already shown inline. The order defines the 1-based image numbers.
pub fn collect_images(html: &str, base: &Url, attachments: &[Attachment]) -> Vec<ImageRef> {
    let by_id: HashMap<&str, &Attachment> = attachments
        .iter()
        .map(|attachment| (attachment.sys_id.as_str(), attachment))
        .collect();
    let mut images: Vec<ImageRef> = Vec::new();

    let document = Html::parse_fragment(html);
    let selector = Selector::parse("img[src]").expect("valid selector");
    for element in document.select(&selector) {
        let src = element.value().attr("src").unwrap_or_default().trim();
        if src.is_empty()
            || images
                .iter()
                .any(|image| image.srcs.iter().any(|s| s == src))
        {
            continue;
        }
        let Some(location) = image_location(src, base) else {
            continue;
        };
        if let Some(existing) = images.iter_mut().find(|image| image.location == location) {
            existing.srcs.push(src.to_owned());
            continue;
        }

        let alt = element
            .value()
            .attr("alt")
            .map(str::trim)
            .filter(|alt| !alt.is_empty());
        let attachment = match &location {
            ImageLocation::Attachment(id) => by_id.get(id.as_str()).copied(),
            _ => None,
        };
        let name = alt
            .map(str::to_owned)
            .or_else(|| {
                attachment
                    .map(|a| a.file_name.trim())
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| default_name(&location));
        let content_type = match &location {
            ImageLocation::Data { content_type, .. } => Some(content_type.clone()),
            _ => attachment
                .map(|a| a.content_type.clone())
                .filter(|ct| !ct.is_empty()),
        };
        images.push(ImageRef {
            name,
            source: ImageSource::Description,
            content_type,
            location,
            srcs: vec![src.to_owned()],
        });
    }

    let inline_ids: HashSet<String> = images
        .iter()
        .filter_map(|image| match &image.location {
            ImageLocation::Attachment(id) => Some(id.clone()),
            _ => None,
        })
        .collect();
    for attachment in attachments {
        if !is_valid_sys_id(&attachment.sys_id)
            || !attachment.content_type.starts_with("image/")
            || inline_ids.contains(&attachment.sys_id)
        {
            continue;
        }
        let name = attachment.file_name.trim();
        images.push(ImageRef {
            name: if name.is_empty() { "Attachment" } else { name }.to_owned(),
            source: ImageSource::Attachment,
            content_type: Some(attachment.content_type.clone()),
            location: ImageLocation::Attachment(attachment.sys_id.clone()),
            srcs: Vec::new(),
        });
    }

    images
}

/// Registers `<img>` sources of journal HTML so their markers match the image list: sources of
/// listed images are added to them, other images are appended (source [`ImageSource::Journal`]).
pub fn link_inline_images(images: &mut Vec<ImageRef>, entries: &[ActivityEntry], base: &Url) {
    let selector = Selector::parse("img[src]").expect("valid selector");
    for html in entries.iter().filter_map(|entry| entry.html.as_deref()) {
        let document = Html::parse_fragment(html);
        for element in document.select(&selector) {
            let src = element.value().attr("src").unwrap_or_default().trim();
            if src.is_empty()
                || images
                    .iter()
                    .any(|image| image.srcs.iter().any(|s| s == src))
            {
                continue;
            }
            let Some(location) = image_location(src, base) else {
                continue;
            };
            if let Some(existing) = images.iter_mut().find(|image| image.location == location) {
                existing.srcs.push(src.to_owned());
                continue;
            }
            let name = element
                .value()
                .attr("alt")
                .map(str::trim)
                .filter(|alt| !alt.is_empty())
                .map_or_else(|| default_name(&location), str::to_owned);
            let content_type = match &location {
                ImageLocation::Data { content_type, .. } => Some(content_type.clone()),
                _ => None,
            };
            images.push(ImageRef {
                name,
                source: ImageSource::Journal,
                content_type,
                location,
                srcs: vec![src.to_owned()],
            });
        }
    }
}

/// Maps raw description `src` attributes to text markers such as `[image 1: screenshot]`.
pub fn description_markers(images: &[ImageRef]) -> HashMap<String, String> {
    images
        .iter()
        .enumerate()
        .flat_map(|(index, image)| {
            let marker = format!("[image {}: {}]", index + 1, image.name);
            image
                .srcs
                .iter()
                .map(move |src| (src.clone(), marker.clone()))
        })
        .collect()
}

fn image_location(src: &str, base: &Url) -> Option<ImageLocation> {
    if src
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
    {
        let (content_type, bytes) = parse_data_uri(src)?;
        return Some(ImageLocation::Data {
            content_type,
            bytes,
        });
    }

    let url = base.join(src).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    Some(match attachment_sys_id(&url, base) {
        Some(id) => ImageLocation::Attachment(id),
        None => ImageLocation::Url(url),
    })
}

fn parse_data_uri(src: &str) -> Option<(String, Vec<u8>)> {
    let (meta, data) = src[5..].split_once(',')?;
    let content_type = meta.strip_suffix(";base64")?.trim().to_ascii_lowercase();
    if !content_type.starts_with("image/") {
        return None;
    }
    let data: String = data.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = STANDARD.decode(data).ok()?;
    Some((content_type, bytes))
}

fn attachment_sys_id(url: &Url, base: &Url) -> Option<String> {
    if url.origin() != base.origin() {
        return None;
    }
    let segments: Vec<&str> = url.path_segments()?.collect();
    let id = match segments.as_slice() {
        [.., "sys_attachment.do"] => url
            .query_pairs()
            .find(|(key, _)| key == "sys_id")
            .map(|(_, value)| value.into_owned())?,
        ["api", "now", "attachment", id, "file"] => (*id).to_owned(),
        _ => return None,
    };
    is_valid_sys_id(&id).then_some(id)
}

pub fn is_valid_sys_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric())
}

fn default_name(location: &ImageLocation) -> String {
    match location {
        ImageLocation::Url(url) => url
            .path_segments()
            .and_then(|mut segments| segments.next_back())
            .filter(|segment| !segment.is_empty())
            .unwrap_or(INLINE_NAME)
            .to_owned(),
        ImageLocation::Attachment(_) => INLINE_NAME.to_owned(),
        ImageLocation::Data { .. } => EMBEDDED_NAME.to_owned(),
    }
}

/// Downloads (or decodes) the image and returns its bytes with a verified image content type.
pub async fn fetch(client: &ServiceNowClient, image: &ImageRef) -> anyhow::Result<Download> {
    let download = match &image.location {
        ImageLocation::Data {
            content_type,
            bytes,
        } => Download {
            bytes: bytes.clone(),
            content_type: Some(content_type.clone()),
        },
        ImageLocation::Attachment(id) => client.attachment_file(id).await?,
        ImageLocation::Url(url) => client.download(url).await?,
    };
    let content_type = image_content_type(download.content_type.as_deref(), &download.bytes)?;
    Ok(Download {
        bytes: download.bytes,
        content_type: Some(content_type),
    })
}

/// Trusts a declared `image/*` type, otherwise sniffs the bytes.
pub fn image_content_type(declared: Option<&str>, bytes: &[u8]) -> anyhow::Result<String> {
    let declared = declared
        .and_then(|ct| ct.split(';').next())
        .map(|ct| ct.trim().to_ascii_lowercase());
    if let Some(ct) = declared.as_deref().filter(|ct| ct.starts_with("image/")) {
        return Ok(ct.to_owned());
    }
    match image::guess_format(bytes) {
        Ok(format) => Ok(format.to_mime_type().to_owned()),
        Err(_) => bail!(
            "downloaded content is not an image ({})",
            declared.as_deref().unwrap_or("unknown type")
        ),
    }
}

fn extension(content_type: &str) -> &'static str {
    match content_type {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" | "image/pjpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/bmp" => "bmp",
        "image/svg+xml" => "svg",
        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
        "image/tiff" => "tiff",
        "image/avif" => "avif",
        _ => "img",
    }
}

/// Builds a safe file name like `INC001-2-screenshot.png`.
pub fn temp_file_name(incident: &str, number: usize, name: &str, content_type: &str) -> String {
    let stem = name
        .rsplit_once('.')
        .map_or(name, |(stem, _)| stem)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(60)
        .collect::<String>();
    let incident: String = incident
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let stem = if stem.trim_matches('_').is_empty() {
        "image".to_owned()
    } else {
        stem
    };
    format!("{incident}-{number}-{stem}.{}", extension(content_type))
}

/// Writes the image into a fresh private temp directory that outlives the process so the
/// browser can still load it.
pub fn write_temp_image(file_name: &str, bytes: &[u8]) -> anyhow::Result<PathBuf> {
    let dir = tempfile::Builder::new()
        .prefix("spc-")
        .tempdir()
        .context("failed to create temporary directory")?
        .keep();
    let path = dir.join(file_name);
    fs::write(&path, bytes).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(path)
}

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

/// Fits an image into terminal cells (about 8x16 px each), preserving aspect ratio and never
/// upscaling beyond its natural size.
fn fit_cells(img_w: u32, img_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (img_w, img_h) = (u64::from(img_w.max(1)), u64::from(img_h.max(1)));
    let mut width = (img_w / 8).clamp(1, u64::from(max_w));
    let mut height = (width * img_h / img_w / 2).max(1);
    if height > u64::from(max_h) {
        height = u64::from(max_h);
        width = (height * 2 * img_w / img_h).clamp(1, u64::from(max_w));
    }
    (width as u32, height as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID_A: &str = "0123456789abcdef0123456789abcdef";
    const ID_B: &str = "fedcba9876543210fedcba9876543210";

    fn base() -> Url {
        Url::parse("https://portal.example/").unwrap()
    }

    fn attachment(sys_id: &str, file_name: &str, content_type: &str) -> Attachment {
        Attachment {
            sys_id: sys_id.into(),
            file_name: file_name.into(),
            content_type: content_type.into(),
        }
    }

    #[test]
    fn collects_inline_images_then_remaining_image_attachments() {
        let html = format!(
            r#"<p>See <img src="sys_attachment.do?sys_id={ID_A}"></p>
            <img alt="Logo" src="https://cdn.example/assets/logo.png">
            <img src="data:image/png;base64,iVBO Rw0K Ggo=">
            <img src="/sys_attachment.do?sys_id={ID_A}&amp;view=true">
            <img src="javascript:alert(1)"><img src=""><img src="data:text/html;base64,PGI+">
            <script>document.write('<img src="/evil.png">')</script>"#
        );
        let attachments = [
            attachment(ID_A, "screenshot.png", "image/png"),
            attachment(ID_B, "error.jpg", "image/jpeg"),
            attachment("cafe", "log.txt", "text/plain"),
        ];

        let images = collect_images(&html, &base(), &attachments);

        let summary: Vec<_> = images
            .iter()
            .map(|image| (image.name.as_str(), image.source))
            .collect();
        assert_eq!(
            summary,
            [
                ("screenshot.png", ImageSource::Description),
                ("Logo", ImageSource::Description),
                (EMBEDDED_NAME, ImageSource::Description),
                ("error.jpg", ImageSource::Attachment),
            ]
        );
        assert_eq!(images[0].location, ImageLocation::Attachment(ID_A.into()));
        assert_eq!(
            images[1].location,
            ImageLocation::Url(Url::parse("https://cdn.example/assets/logo.png").unwrap())
        );
        assert_eq!(
            images[2].location,
            ImageLocation::Data {
                content_type: "image/png".into(),
                bytes: vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a],
            }
        );

        let markers = description_markers(&images);
        assert_eq!(
            markers[&format!("/sys_attachment.do?sys_id={ID_A}&view=true")],
            "[image 1: screenshot.png]"
        );
        assert_eq!(markers.len(), 4);
    }

    #[test]
    fn recognizes_attachment_urls_only_on_portal_origin() {
        let api = Url::parse(&format!(
            "https://portal.example/api/now/attachment/{ID_B}/file"
        ))
        .unwrap();
        let foreign = Url::parse(&format!(
            "https://other.example/sys_attachment.do?sys_id={ID_A}"
        ))
        .unwrap();
        let injected =
            Url::parse("https://portal.example/sys_attachment.do?sys_id=a^ORsys_id!=b").unwrap();

        assert_eq!(attachment_sys_id(&api, &base()), Some(ID_B.into()));
        assert_eq!(attachment_sys_id(&foreign, &base()), None);
        assert_eq!(attachment_sys_id(&injected, &base()), None);
    }

    #[test]
    fn determines_content_type_and_rejects_non_images() {
        let png = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        assert_eq!(
            image_content_type(Some("image/JPEG; charset=x"), b"").unwrap(),
            "image/jpeg"
        );
        assert_eq!(
            image_content_type(Some("application/octet-stream"), &png).unwrap(),
            "image/png"
        );
        let error = image_content_type(Some("text/html"), b"<html>").unwrap_err();
        assert!(error.to_string().contains("text/html"), "{error}");
    }

    #[test]
    fn builds_sanitized_temp_file_names() {
        assert_eq!(
            temp_file_name("INC001", 2, "my screen/shot.PNG", "image/png"),
            "INC001-2-my_screen_shot.png"
        );
        assert_eq!(
            temp_file_name("../INC", 1, "../..", "image/x-unknown"),
            "INC-1-image.img"
        );
    }

    #[test]
    fn fits_images_into_terminal_cells() {
        assert_eq!(fit_cells(80, 40, 100, 40), (10, 2));
        assert_eq!(fit_cells(1920, 1080, 100, 40), (100, 28));
        assert_eq!(fit_cells(400, 4000, 100, 40), (8, 40));
    }
}
