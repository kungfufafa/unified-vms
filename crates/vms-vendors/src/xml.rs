//! Tiny namespace-agnostic XML reader sufficient for ISAPI documents.

/// Inner content of every element whose local name is `tag` (non-nested).
pub(crate) fn elements<'a>(doc: &'a str, tag: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel) = doc[pos..].find('<') {
        let start = pos + rel + 1;
        let name_end = doc[start..]
            .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
            .map(|i| start + i)
            .unwrap_or(doc.len());
        let name = &doc[start..name_end];
        pos = name_end;
        if name.starts_with(['/', '?', '!']) || local(name) != tag {
            continue;
        }
        let Some(gt) = doc[name_end..].find('>').map(|i| name_end + i) else {
            break;
        };
        if doc[..gt].ends_with('/') {
            out.push("");
            pos = gt + 1;
            continue;
        }
        let close = format!("</{name}>");
        let Some(end) = doc[gt + 1..].find(&close).map(|i| gt + 1 + i) else {
            break;
        };
        out.push(&doc[gt + 1..end]);
        pos = end + close.len();
    }
    out
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

pub(crate) fn text(doc: &str, tag: &str) -> Option<String> {
    elements(doc, tag)
        .first()
        .map(|s| unescape(s.trim()))
        .filter(|s| !s.is_empty())
}

pub(crate) fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

pub(crate) fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_elements_ignoring_namespaces_and_attributes() {
        let doc = r#"<?xml version="1.0"?><a:List xmlns:a="x"><a:Item version="2"><id>1</id>
            <name>Gate &amp; Yard</name></a:Item><a:Item><id>2</id><name/></a:Item></a:List>"#;
        let items = elements(doc, "Item");
        assert_eq!(items.len(), 2);
        assert_eq!(text(items[0], "name").as_deref(), Some("Gate & Yard"));
        assert_eq!(text(items[1], "name"), None);
        assert_eq!(text(doc, "missing"), None);
    }
}
