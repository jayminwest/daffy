//! The request body: fixed key order, no whitespace, cache breakpoints only
//! where `core/context.md` puts them.

use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value as Json};

use super::{Message, ProviderConfig, Request};

/// The body keys, in wire order. serde writes struct fields in declaration
/// order, so this order is part of the request bytes. Never reorder it.
#[derive(Serialize)]
struct Body<'a> {
    model: &'a str,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Json::is_null")]
    thinking: &'a Json,
    /// `reasoning`, as the effort level (`core/provider.md`, "Request").
    /// `None` leaves the key out: the bytes of a request with no level.
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<OutputConfig<'a>>,
    system: Vec<TextBlock<'a>>,
    tools: &'a RawValue,
    messages: Vec<Message>,
    stream: bool,
    provider: Pin<'a>,
    session_id: &'a str,
}

/// The request's `output_config`: what the model does with the call. daffy
/// sets only the effort level.
#[derive(Serialize)]
struct OutputConfig<'a> {
    effort: &'a str,
}

#[derive(Serialize)]
struct TextBlock<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<CacheControl>,
}

#[derive(Serialize)]
struct CacheControl {
    #[serde(rename = "type")]
    kind: &'static str,
    ttl: &'static str,
}

#[derive(Serialize)]
struct Pin<'a> {
    order: [&'a str; 1],
    allow_fallbacks: bool,
}

/// The body of `POST <base_url>/messages` for `req`. The same `req` and
/// `cfg` give the same bytes in every run and every binary version.
///
/// Breakpoints: after system block 1 (identity), after the last system
/// block (the handoff, or a context function's last block), and on the last
/// block of the last message. Any other
/// `cache_control` in a message block is dropped.
#[must_use]
pub fn serialize(req: &Request, cfg: &ProviderConfig) -> Vec<u8> {
    let ttl = req.cache_ttl.as_str();
    let text = |text, breakpoint: bool| TextBlock {
        kind: "text",
        text,
        cache_control: breakpoint.then_some(CacheControl { kind: "ephemeral", ttl }),
    };
    let last = req.messages.len().checked_sub(1);
    let messages = req
        .messages
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let n = m.content.len();
            let content = m
                .content
                .iter()
                .enumerate()
                .map(|(j, block)| {
                    let mut block = block.clone();
                    if let Json::Object(o) = &mut block {
                        o.remove("cache_control");
                        if Some(i) == last && j + 1 == n {
                            o.insert("cache_control".into(), cache_control(ttl));
                        }
                    }
                    block
                })
                .collect();
            Message { role: m.role, content }
        })
        .collect();
    let body = Body {
        model: &req.model,
        max_tokens: req.max_tokens,
        thinking: &req.thinking,
        output_config: req.reasoning.map(|r| OutputConfig { effort: r.as_str() }),
        system: system(&req.system.blocks, text),
        tools: &req.tools,
        messages,
        stream: true,
        provider: Pin { order: [req.pinned(cfg)], allow_fallbacks: false },
        session_id: &cfg.session_id,
    };
    // Plain fields, Json values and a RawValue cannot fail to serialize.
    serde_json::to_vec(&body).unwrap_or_default()
}

/// The system blocks, with a breakpoint after the first and after the last.
fn system<'a>(
    blocks: &'a [String],
    text: impl Fn(&'a str, bool) -> TextBlock<'a>,
) -> Vec<TextBlock<'a>> {
    let last = blocks.len().saturating_sub(1);
    blocks.iter().enumerate().map(|(i, b)| text(b, i == 0 || i == last)).collect()
}

fn cache_control(ttl: &str) -> Json {
    let mut c = Map::new();
    c.insert("type".into(), "ephemeral".into());
    c.insert("ttl".into(), ttl.into());
    Json::Object(c)
}

/// Tokens for `bytes` of text that has no `usage` yet, rounded up.
#[must_use]
pub fn estimate(bytes: u64, cfg: &ProviderConfig) -> u64 {
    bytes.div_ceil(u64::from(cfg.bytes_per_token.max(1)))
}

/// The tokens one image block counts for in an estimate: about what the API
/// charges for an image it scales to its largest size.
pub const IMAGE_TOKENS: u64 = 1600;

/// The estimate of `messages`: [`estimate`] of their JSON bytes with each
/// image block's `data` counted as empty, plus [`IMAGE_TOKENS`] per image
/// block (`core/provider.md`, "Functions").
#[must_use]
pub fn estimate_messages(messages: &[Message], cfg: &ProviderConfig) -> u64 {
    let (bytes, images) = sized(messages);
    estimate(bytes, cfg) + images * IMAGE_TOKENS
}

/// The parts of [`estimate_messages`]: the JSON bytes of `messages` with
/// each image block's `data` empty (0 for no messages), and the number of
/// image blocks. Sums of both over slices of a tail give the estimate of
/// the whole.
#[must_use]
pub fn sized(messages: &[Message]) -> (u64, u64) {
    if messages.is_empty() {
        return (0, 0);
    }
    let mut stripped = messages.to_vec();
    let images: u64 =
        stripped.iter_mut().flat_map(|m| m.content.iter_mut()).map(strip_images).sum();
    let bytes = serde_json::to_vec(&stripped).map_or(0, |b| b.len());
    (u64::try_from(bytes).unwrap_or(u64::MAX), images)
}

/// The estimate of the body of `req`, as [`estimate_messages`] counts its
/// images.
#[must_use]
pub fn estimate_request(req: &Request, cfg: &ProviderConfig) -> u64 {
    let mut stripped = req.clone();
    let images: u64 =
        stripped.messages.iter_mut().flat_map(|m| m.content.iter_mut()).map(strip_images).sum();
    let bytes = serialize(&stripped, cfg).len();
    estimate(u64::try_from(bytes).unwrap_or(u64::MAX), cfg) + images * IMAGE_TOKENS
}

/// Empties the `data` of each image block in `v`, at any depth (a
/// `tool_result` holds its image in `content`). Returns how many it found.
fn strip_images(v: &mut Json) -> u64 {
    match v {
        Json::Array(a) => a.iter_mut().map(strip_images).sum(),
        Json::Object(o) => {
            if o.get("type").and_then(Json::as_str) == Some("image")
                && let Some(Json::Object(source)) = o.get_mut("source")
                && let Some(data) = source.get_mut("data")
            {
                *data = Json::String(String::new());
                return 1;
            }
            o.values_mut().map(strip_images).sum()
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::strip_images;

    #[test]
    fn an_image_in_a_tool_result_loses_its_data_and_nothing_else() {
        let mut v = json!({
            "type": "tool_result",
            "content": [
                {"type": "text", "text": "a.png"},
                {
                    "type": "image",
                    "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"},
                },
            ],
        });
        assert_eq!(strip_images(&mut v), 1);
        assert_eq!(v["content"][0], json!({"type": "text", "text": "a.png"}));
        assert_eq!(v["content"][1]["source"]["media_type"], json!("image/png"));
        assert_eq!(v["content"][1]["source"]["data"], json!(""));
    }

    #[test]
    fn images_count_at_any_depth_and_text_blocks_do_not() {
        let mut v = json!([
            [{"type": "image", "source": {"type": "base64", "data": "AAAA"}}],
            {"a": {"b": [{"c": {"type": "image", "source": {"data": "BBBB"}}}]}},
            {"type": "text", "text": "not an image"},
        ]);
        assert_eq!(strip_images(&mut v), 2);
        assert_eq!(v[0][0]["source"]["data"], json!(""));
        assert_eq!(v[1]["a"]["b"][0]["c"]["source"]["data"], json!(""));
        assert_eq!(v[2], json!({"type": "text", "text": "not an image"}));
    }

    #[test]
    fn a_string_that_shows_an_image_block_is_left_whole() {
        let text = r#"{"type":"image","source":{"type":"base64","data":"AAAA"}}"#;
        let mut v = json!({"type": "text", "text": text, "note": "a \"quoted\" } { brace"});
        assert_eq!(strip_images(&mut v), 0);
        assert_eq!(v["text"], json!(text));
        assert_eq!(v["note"], json!("a \"quoted\" } { brace"));
    }

    #[test]
    fn an_image_block_without_a_data_field_is_left_alone() {
        for mut v in [
            json!({"type": "image"}),
            json!({"type": "image", "source": "base64"}),
            json!({"type": "image", "source": {"type": "base64"}}),
        ] {
            let before = v.clone();
            assert_eq!(strip_images(&mut v), 0, "{before}");
            assert_eq!(v, before);
        }
        // `data` of another JSON type is emptied all the same.
        let mut v = json!({"type": "image", "source": {"data": 5}});
        assert_eq!(strip_images(&mut v), 1);
        assert_eq!(v["source"]["data"], json!(""));
    }

    #[test]
    fn empty_and_scalar_json_counts_no_image() {
        for mut v in [json!([]), json!({}), json!([[]]), json!([{}])] {
            assert_eq!(strip_images(&mut v), 0, "{v}");
        }
        for mut v in [json!(0), json!("x"), json!(null)] {
            assert_eq!(strip_images(&mut v), 0, "{v}");
        }
    }

    #[test]
    fn an_image_deep_under_arrays_and_objects_is_found() {
        let mut v = json!({"type": "image", "source": {"data": "AAAA"}});
        for _ in 0..100 {
            v = json!([{"more": [v]}]);
        }
        assert_eq!(strip_images(&mut v), 1);
    }
}
