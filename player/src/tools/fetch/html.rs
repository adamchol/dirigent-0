use anyhow::ensure;
use htmd::{element_handler::Handlers, options::Options, Element, HtmlToMarkdown};
use html5ever::{parse_document, tendril::TendrilSink};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use url::Url;

// Keep hidden examples and disclosure widgets. Target page chrome, not whole
// sidebars or arbitrary elements carrying `hidden` or `display: none`.
fn keep(node: &Handle) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return !matches!(node.data, NodeData::Comment { .. });
    };
    if matches!(
        name.local.as_ref(),
        "script" | "style" | "template" | "noscript" | "iframe"
    ) {
        return false;
    }
    !attrs.borrow().iter().any(|a| match a.name.local.as_ref() {
        "role" => matches!(&*a.value, "banner" | "contentinfo"),
        "class" | "id" => a.value.split_ascii_whitespace().any(|word| {
            matches!(
                word,
                "cookie-banner"
                    | "cookie-consent"
                    | "onetrust-banner-sdk"
                    | "advertisement"
                    | "adsbygoogle"
                    | "site-header"
                    | "site-footer"
                    | "navbar"
                    | "social-share"
            )
        }),
        _ => false,
    })
}

pub fn markdown(html: &str, url: &Url) -> anyhow::Result<String> {
    let root = parse_document(RcDom::default(), Default::default())
        .one(html)
        .document;
    let mut base = None;
    let mut stack = vec![(root.clone(), 0)];
    let mut link_bytes = 0;
    while let Some((node, depth)) = stack.pop() {
        // Bound recursion in the Markdown walker and expansion of relative URLs.
        ensure!(depth < 128, "HTML nested too deeply");
        if let NodeData::Element { name, attrs, .. } = &node.data {
            let tag = name.local.as_ref();
            attrs.borrow_mut().retain_mut(|a| {
                let attr = a.name.local.as_ref();
                if tag == "base" && attr == "href" && base.is_none() {
                    base = url.join(&a.value).ok().filter(|u| {
                        matches!(u.scheme(), "http" | "https") && u.as_str().len() <= 8192
                    });
                }
                if matches!((tag, attr), ("a", "href") | ("img", "src")) {
                    let Ok(target) = base.as_ref().unwrap_or(url).join(&a.value) else {
                        return false;
                    };
                    if !matches!(target.scheme(), "http" | "https" | "mailto") {
                        return false;
                    }
                    link_bytes += target.as_str().len();
                    a.value = target.as_str().into();
                }
                !attr.starts_with("on") && attr != "style"
            });
            ensure!(link_bytes <= 16 * 1024 * 1024, "Too many expanded links");
        }
        let mut children = node.children.borrow_mut();
        children.retain(keep);
        stack.extend(children.iter().rev().map(|n| (n.clone(), depth + 1)));
    }
    let converter = HtmlToMarkdown::builder()
        .options(Options {
            bare_pre_as_code_block: true,
            pad_table_cells: false,
            ..Default::default()
        })
        .skip_tags(vec!["head"])
        .add_handler(vec!["table"], |handlers: &dyn Handlers, el: &Element| {
            let mut tables = 0;
            let complex = el
                .node
                .find(|n| {
                    if n.tag_name() == Some("table") {
                        tables += 1;
                    }
                    tables > 1 || n.attr("rowspan").is_some() || n.attr("colspan").is_some()
                })
                .is_some();
            if complex || el.node.find(|n| n.tag_name() == Some("th")).is_none() {
                Some(format!("\n\n{}\n\n", el.node.html()).into())
            } else {
                handlers.fallback(el)
            }
        })
        .add_handler(vec!["input"], |_: &dyn Handlers, el: &Element| {
            (el.node.attr("type").as_deref() == Some("checkbox")).then(|| {
                if el.node.attr("checked").is_some() {
                    "[x] ".into()
                } else {
                    "[ ] ".into()
                }
            })
        })
        .add_handler(vec!["aside", "div"], |h: &dyn Handlers, el: &Element| {
            let class = el.node.attr("class");
            let label = class
                .as_deref()
                .unwrap_or_default()
                .split_ascii_whitespace()
                .find(|c| {
                    matches!(
                        *c,
                        "warning" | "caution" | "danger" | "important" | "note" | "tip"
                    )
                });
            match label {
                Some(label) => Some(
                    format!(
                        "\n\n**{}:** {}\n\n",
                        label.to_uppercase(),
                        h.walk_children_content(el.node, el.context).trim()
                    )
                    .into(),
                ),
                None => h.fallback(el),
            }
        })
        .add_handler(vec!["math"], |_: &dyn Handlers, el: &Element| {
            Some(el.node.html().into())
        })
        .add_handler(vec!["summary", "dt"], |h: &dyn Handlers, el: &Element| {
            Some(
                format!(
                    "\n\n**{}**\n\n",
                    h.walk_children_content(el.node, el.context).trim()
                )
                .into(),
            )
        })
        .build();
    Ok(converter.convert(root)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn technical_documentation() {
        let doc = markdown(r#"<head><base href="/guide/"></head><div class="cookie-banner">cookies</div>
            <h1>API</h1><details><summary>Authentication</summary><code>token</code></details>
            <div hidden><pre><code class="language-rust">let x = 1;
    foo();</code></pre></div><div style="display:none"><pre><code class="language-python">print(1)</code></pre></div>
            <table><tr><th>Parameter</th><th>Required</th></tr><tr><td>model</td><td>yes</td></tr></table>
            <table><tr><th colspan="2">Grouped</th></tr><tr><td>A</td><td>B</td></tr></table>
            <a href="intro">link</a><script>tracker</script><figure><img alt="chart" src="/diagram"><figcaption>Flow</figcaption></figure>
            <aside class="warning">Danger</aside><math><mi>α</mi></math><p>unclosed"#,
            &Url::parse("https://example.org/api").unwrap()).unwrap();
        for part in [
            "# API",
            "Authentication",
            "`token`",
            "```rust",
            "\n    foo();",
            "```python",
            "print(1)",
            "| Parameter",
            "model",
            "colspan=\"2\"",
            "[link](https://example.org/guide/intro)",
            "![chart](https://example.org/diagram)",
            "Flow",
            "**WARNING:** Danger",
            "<mi>α</mi>",
            "unclosed",
        ] {
            assert!(doc.contains(part), "missing {part}: {doc}");
        }
        assert!(!doc.contains("tracker") && !doc.contains("cookies"));
    }
}
