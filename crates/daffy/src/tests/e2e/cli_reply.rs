//! A `send` to an item's source shows in `daffy chat`.

use super::Scenario;

// spec/milestones.md M0 done-when 6.
#[test]
fn a_send_to_the_item_s_source_shows_in_the_cli() {
    let mut m = Scenario::new("cli_reply", "");
    m.send("Use the send tool to reply to this item's source with the text: pong");
    m.settle();
    let r = m.daffy(&["chat", "--since", "0"]);
    assert_eq!(r.code, 0, "{}", r.err);
    let reply = r.out.lines().find(|l| l.contains(" e2e: ")).unwrap_or_default();
    assert!(reply.contains("pong"), "{}", r.out);
    // The `cli` adapter's contract suite: agentd's
    // `channels::cli::tests::contract::cli_passes_the_channel_contract`.
    m.finish();
}
