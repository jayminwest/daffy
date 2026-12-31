//! A minimal XML reader for EC2 and SSM Query API responses
//! (`fleetd/self-hosted.md`, "AWS driver contract (`Driver::Aws`)"): no XML
//! dependency, only the `<tag>text</tag>` shapes those APIs answer.

/// One EC2 instance of a `DescribeInstances` or `RunInstances` answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsInstance {
    /// EC2 instance id (`i-...`).
    pub instance_id: String,
    /// Lifecycle state (`pending`, `running`, `stopping`, `stopped`, ...).
    pub state: String,
    /// Instance tags as `(key, value)` pairs.
    pub tags: Vec<(String, String)>,
}

/// The `<Code>` and `<Message>` of an `<Error>` answer, if `xml` is one.
#[must_use]
pub fn parse_error(xml: &str) -> Option<(String, String)> {
    let code = element_text(xml, "Code")?;
    let message = element_text(xml, "Message").unwrap_or_default();
    Some((code, message))
}

/// The text of the first `<tag>...</tag>` element in `xml`, unescaped.
#[must_use]
pub fn element_text(xml: &str, tag: &str) -> Option<String> {
    first_span(xml, tag).map(unescape)
}

/// Every instance of the `<instancesSet>` blocks of a `DescribeInstances`
/// or `RunInstances` answer.
///
/// # Errors
///
/// The `<Code>` and `<Message>` of an `<Error>` answer, or `xml` that is
/// not an EC2 instance answer.
pub fn parse_instances(xml: &str) -> Result<Vec<AwsInstance>, String> {
    if let Some((code, message)) = parse_error(xml) {
        return Err(format!("{code}: {message}"));
    }
    let mut out = Vec::new();
    for set in spans(xml, "instancesSet") {
        for item in items(set) {
            if let Some(instance) = instance_from(item) {
                out.push(instance);
            }
        }
    }
    if out.is_empty() && !xml.contains("instancesSet") && !xml.contains("reservationSet") {
        return Err("not an EC2 DescribeInstances or RunInstances answer".into());
    }
    Ok(out)
}

fn instance_from(item: &str) -> Option<AwsInstance> {
    let instance_id = first_span(item, "instanceId").map(unescape)?;
    let state = first_span(item, "instanceState")
        .and_then(|inner| first_span(inner, "name"))
        .map(unescape)
        .unwrap_or_default();
    let tags = first_span(item, "tagSet").map(tags_from).unwrap_or_default();
    Some(AwsInstance { instance_id, state, tags })
}

fn tags_from(set: &str) -> Vec<(String, String)> {
    items(set)
        .into_iter()
        .filter_map(|tag| {
            let key = first_span(tag, "key").map(unescape)?;
            let value = first_span(tag, "value").map(unescape).unwrap_or_default();
            Some((key, value))
        })
        .collect()
}

/// The inner text of the first `<tag>` element in `xml`.
fn first_span<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    spans(xml, tag).into_iter().next()
}

/// The inner text of each `<tag>` element in `xml`, in document order.
fn spans<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(open.as_str()) {
        let after = &rest[start + open.len()..];
        let Some(end) = after.find(close.as_str()) else { break };
        out.push(&after[..end]);
        rest = &after[end + close.len()..];
    }
    out
}

/// The inner text of each top-level `<item>` element in `block`, counting
/// nested `<item>` elements (a pass's tags are items inside its item).
fn items(block: &str) -> Vec<&str> {
    const OPEN: &str = "<item>";
    const CLOSE: &str = "</item>";
    let mut out = Vec::new();
    let mut depth = 0_u32;
    let mut start = None;
    let mut at = 0;
    while let Some(offset) = block[at..].find('<') {
        let pos = at + offset;
        let rest = &block[pos..];
        if rest.starts_with(OPEN) {
            if depth == 0 {
                start = Some(pos + OPEN.len());
            }
            depth += 1;
            at = pos + OPEN.len();
        } else if rest.starts_with(CLOSE) {
            let top = if depth == 1 { start.take() } else { None };
            if let Some(from) = top {
                out.push(&block[from..pos]);
            }
            depth = depth.saturating_sub(1);
            at = pos + CLOSE.len();
        } else {
            at = pos + 1;
        }
    }
    out
}

/// Replaces the five XML entities of EC2 answers: `&amp;`, `&lt;`, `&gt;`,
/// `&quot;` and `&apos;`.
fn unescape(text: &str) -> String {
    const ENTITIES: [(&str, char); 5] =
        [("&amp;", '&'), ("&lt;", '<'), ("&gt;", '>'), ("&quot;", '"'), ("&apos;", '\'')];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let decoded = ENTITIES
            .iter()
            .find_map(|&(entity, ch)| tail.strip_prefix(entity).map(|after| (after, ch)));
        match decoded {
            Some((after, ch)) => {
                out.push(ch);
                rest = after;
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}
