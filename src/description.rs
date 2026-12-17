use htmd::HtmlToMarkdown;

/// Converts the rich HTML description to Markdown, falling back to the plain text description.
pub fn description_markdown(html: &str, plain_text: &str) -> Option<String> {
    if !html.trim().is_empty() {
        let converter = HtmlToMarkdown::builder()
            .skip_tags(vec!["script", "style"])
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
    use super::description_markdown;

    #[test]
    fn converts_rich_html_and_drops_scripts() {
        let markdown = description_markdown(
            r#"<h1>Heading</h1><p>Read <a href="https://example.invalid/docs">docs</a>.</p><ul><li>First</li></ul><script>secret()</script><style>.hidden{}</style>"#,
            "Plain fallback",
        )
        .unwrap();

        assert!(markdown.contains("# Heading"));
        assert!(markdown.contains("[docs](https://example.invalid/docs)"));
        assert!(markdown.contains("First"));
        assert!(!markdown.contains("secret"));
        assert!(!markdown.contains(".hidden"));
    }

    #[test]
    fn falls_back_to_plain_text_then_none() {
        assert_eq!(
            description_markdown(" <script>ignored()</script> ", " Plain fallback "),
            Some("Plain fallback".to_owned())
        );
        assert_eq!(description_markdown(" \n ", "\t"), None);
    }
}
