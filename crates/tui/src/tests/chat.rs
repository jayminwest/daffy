//! The `/chat/*` pages in the terminal: the tags of safe Markdown, images
//! and file inputs, the feed's patches and its `data-after` stream cursor.

use crate::html;
use crate::layout::{View, layout};
use crate::page::Page;
use crate::style::plain;
use crate::vocab;

/// The markup of a DM page as the `ui` components write it: every tag and
/// class the chat pages use.
const DM: &str = r#"<header id="top" class="hd"><b><a href="/">fleet</a></b>
<nav id="menu" class="menu"><span><a href="/chat">Chat</a><span id="chat-count" class="count">2</span></span></nav></header>
<main><h1>Chat with pm</h1>
<div id="messages" data-after="5">
<div id="msg-1"><div class="bar"><b>operator</b> <span class="time gray"><span title="Mon 09:00">Mon 09:00</span></span></div>
<h1>Title</h1><h4>Small</h4><h5>Smaller</h5><h6>Smallest</h6>
<p>One <strong>bold</strong> and <em>em</em> and <code>x</code> and a <a href="https://example.com">link</a><br>
next line</p>
<ol>
<li>first</li>
<li>second</li>
</ol>
<ul>
<li>a</li>
<li>b</li>
</ul>
<pre class="code"><code>let x = 1 &lt; 2;
</code></pre>
<div class="bar"><img src="/chat/blobs/abc" alt="screen.png"><a href="/chat/blobs/def">build.log</a> <span class="small gray">12 B</span></div>
<details class="more"><summary>Redact…</summary>
<div class="box note"><p>run daffy purge on pm.</p></div>
<form id="redact-1" class="action" method="post" action="/chat/messages/1/redact"><input type="hidden" name="back" value="/chat/dm/pm"><button class="danger">Redact message</button></form></details>
</div></div>
<span id="chat-read" data-read="/chat/dm/pm/read" data-through="5" hidden></span>
<form id="composer" method="post" action="/chat/dm/pm" enctype="multipart/form-data" data-chat-composer data-blob="/chat/dm/pm/blob">
<label for="msg" class="small gray">Msg</label>
<input type="hidden" name="msg_id" value="abc">
<textarea id="msg" name="text" rows="4"></textarea>
<div id="composer-files" class="bar"></div>
<div class="bar"><input type="file" name="file" multiple aria-label="Attach files"><button><b>Send</b></button></div>
</form>
</main>"#;

const EMPTY: &str = concat!(
    r#"<div id="messages" data-after="0">"#,
    r#"<p id="messages-empty" class="gray">No messages yet.</p></div>"#,
);

/// `markup` laid out at `width` columns, as text.
fn shown(markup: &str, width: usize) -> String {
    let lines = layout(&html::parse(markup), width, &View::default()).lines;
    lines.iter().map(|l| plain(l).trim_end().to_owned()).collect::<Vec<_>>().join("\n")
}

#[test]
fn the_chat_pages_use_only_known_tags_and_classes() {
    assert_eq!(vocab::unknown(&html::parse(DM)), Vec::<String>::new());
    for (width, open, hints) in [(40, false, true), (80, true, false), (160, false, true)] {
        let rendered = crate::render(DM, width, open, hints);
        assert_eq!(rendered.unknown, Vec::<String>::new(), "{width}");
        let wide = rendered.lines.iter().find(|l| l.chars().count() > width);
        assert_eq!(wide, None, "{width} columns: {wide:?}");
        assert!(rendered.lines.len() > 5, "{width}: {:?}", rendered.lines);
    }
}

#[test]
fn an_image_shows_its_alt_text_and_wraps_at_phone_width() {
    let image = r#"<div class="bar"><img src="/chat/blobs/abc" alt="screen.png"></div>"#;
    assert!(shown(image, 80).contains("[image: screen.png]"));
    let bare = r#"<div class="bar"><img src="/chat/blobs/abc" alt=""></div>"#;
    assert!(shown(bare, 80).contains("[image]"));
    let alt = "a".repeat(80);
    let long = format!(r#"<div class="bar"><img src="/chat/blobs/abc" alt="{alt}"></div>"#);
    let text = shown(&long, 40);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.iter().all(|l| l.chars().count() <= 40), "{text}");
    assert_eq!(lines.join(""), format!("[image: {alt}]"));
}

#[test]
fn a_file_input_is_a_marker_not_a_text_box() {
    let markup = concat!(
        r#"<div class="bar"><input type="file" name="file" multiple aria-label="Attach files">"#,
        r#"<button><b>Send</b></button></div>"#,
    );
    let laid = layout(&html::parse(markup), 40, &View::default());
    let text: Vec<String> = laid.lines.iter().map(|l| plain(l).trim_end().to_owned()).collect();
    let text = text.join("\n");
    assert!(text.contains("[attach]") && text.contains("[ Send ]"), "{text}");
    // Only the button is a focus target: the file input is not editable.
    assert_eq!(laid.focus.len(), 1, "{:?}", laid.focus);
}

#[test]
fn append_adds_a_message_and_remove_clears_the_empty_note() {
    let mut page = Page::new("/chat/dm/pm", 200, EMPTY);
    assert_eq!(page.stream(), "/chat/dm/pm/stream?after=0");
    assert!(page.apply(r#"{"id":"messages","op":"append","html":"<div id=\"msg-1\">one</div>"}"#));
    assert!(page.element("#messages").unwrap().text().contains("one"));
    assert!(page.apply(r#"{"id":"messages-empty","op":"remove"}"#));
    assert_eq!(page.element("#messages").unwrap().text(), "one");
    assert!(page.apply(r#"{"id":"messages","op":"append","html":"<div id=\"msg-2\">two</div>"}"#));
    assert_eq!(page.element("#messages").unwrap().text(), "onetwo");
    assert!(!page.apply(r#"{"id":"gone","op":"append","html":"<p>x</p>"}"#));
}

#[test]
fn the_stream_uses_data_after_when_the_feed_has_no_follow_list() {
    let feed = r#"<div id="messages" data-after="5"><div id="msg-5">five</div></div>"#;
    assert_eq!(Page::new("/chat/dm/pm", 200, feed).stream(), "/chat/dm/pm/stream?after=5");
    let room = r#"<div id="messages" data-after="10"><div id="msg-10">ten</div></div>"#;
    assert_eq!(
        Page::new("/chat/rooms/stress-ops/6", 200, room).stream(),
        "/chat/rooms/stress-ops/6/stream?after=10"
    );
    assert_eq!(
        Page::new("/chat/dm/pm?x=1", 200, feed).stream(),
        "/chat/dm/pm/stream?x=1&after=5"
    );
    assert_eq!(Page::new("/chat", 200, "<p>no feed</p>").stream(), "/chat/stream");
}
