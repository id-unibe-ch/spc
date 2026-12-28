use std::collections::HashMap;

use htmd::{
    HtmlToMarkdown,
    element_handler::{Element, HandlerResult, Handlers},
};

/// Converts the rich HTML description to Markdown, falling back to the plain text description.
/// `<img>` elements are replaced by their marker (keyed by raw `src`) or dropped.
pub fn description_markdown(
    html: &str,
    plain_text: &str,
    image_markers: &HashMap<String, String>,
) -> Option<String> {
    if !html.trim().is_empty() {
        let markers = image_markers.clone();
        let converter = HtmlToMarkdown::builder()
            .skip_tags(vec!["script", "style"])
            .add_handler(
                vec!["img"],
                move |_: &dyn Handlers, element: &Element| -> Option<HandlerResult> {
                    let src = element.node.attr("src")?;
                    let marker = markers.get(src.trim())?;
                    Some(marker.clone().into())
                },
            )
            .build();
        if let Ok(markdown) = converter.convert(html) {
            let markdown = markdown.trim();
            if !markdown.is_empty() {
                return Some(markdown.to_owned());
            }
        }
    }

    let plain_text = plain_text.trim();
    (!plain_text.is_empty()).then(|| plain_text.to_owned())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::description_markdown;

    #[test]
    fn converts_rich_html_and_drops_scripts() {
        let markdown = description_markdown(
            r#"<h1>Heading</h1><p>Read <a href="https://example.invalid/docs">docs</a>.</p><ul><li>First</li></ul><script>secret()</script><style>.hidden{}</style>"#,
            "Plain fallback",
            &HashMap::new(),
        )
        .unwrap();

        assert!(markdown.contains("# Heading"));
        assert!(markdown.contains("[docs](https://example.invalid/docs)"));
        assert!(markdown.contains("First"));
        assert!(!markdown.contains("secret"));
        assert!(!markdown.contains(".hidden"));
    }

    #[test]
    fn replaces_images_with_markers_and_drops_unknown_ones() {
        let markers = HashMap::from([("/a.png".to_owned(), "[image 1: shot]".to_owned())]);

        let markdown = description_markdown(
            r#"<p>Before <img src=" /a.png " alt="x"> after <img src="javascript:x()"></p>"#,
            "",
            &markers,
        )
        .unwrap();

        assert_eq!(markdown, "Before [image 1: shot] after");
    }

    #[test]
    fn falls_back_to_plain_text_then_none() {
        assert_eq!(
            description_markdown(
                " <script>ignored()</script> ",
                " Plain fallback ",
                &HashMap::new()
            ),
            Some("Plain fallback".to_owned())
        );
        assert_eq!(description_markdown(" \n ", "\t", &HashMap::new()), None);
    }
}
