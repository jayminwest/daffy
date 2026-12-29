//! Who receives a message, and the mentions that decide.

use super::agent;
use crate::fleet::AgentName;
use crate::fleet::chat::{
    Addressed, Conversation, Delivery, Mentions, MessageId, Place, RoomContext, Sender, Wake,
    mentions, room_delivery, route,
};

fn pm() -> AgentName {
    agent("pm")
}

fn ops() -> AgentName {
    agent("ops")
}

fn delivery(agent: AgentName, addressed: Addressed, wake: Wake) -> Delivery {
    Delivery { agent, addressed, wake }
}

fn ctx(agent: &AgentName, mentioned: bool, broadcast: bool, in_thread: bool) -> RoomContext<'_> {
    RoomContext { agent, mentioned, broadcast, in_thread }
}

fn top(conversation: Conversation) -> Place {
    Place::top(conversation)
}

fn reply(conversation: Conversation, root: i64) -> Place {
    Place::in_thread(conversation, MessageId(root))
}

fn room() -> Conversation {
    Conversation::room(super::room("ops"))
}

fn operator() -> Sender {
    Sender::Operator("op".to_owned())
}

#[test]
fn a_dm_reaches_the_agent_and_wakes_it() {
    let got = route(&top(Conversation::dm(pm())), &operator(), &[]);
    assert_eq!(got, vec![delivery(pm(), Addressed::Dm, Wake::Now)]);
}

#[test]
fn a_dm_to_oneself_delivers_nothing() {
    let got = route(&top(Conversation::dm(pm())), &Sender::Agent(pm()), &[]);
    assert_eq!(got, vec![]);
}

#[test]
fn a_mention_beats_a_broadcast() {
    let (pm, ops) = (pm(), ops());
    let contexts = [ctx(&pm, true, true, false), ctx(&ops, false, true, false)];
    let got = route(&top(room()), &operator(), &contexts);
    let want = vec![
        delivery(pm, Addressed::Mention, Wake::Now),
        delivery(ops, Addressed::Broadcast, Wake::Now),
    ];
    assert_eq!(got, want);
}

#[test]
fn a_room_never_delivers_to_its_sender() {
    let (pm, ops) = (pm(), ops());
    let contexts = [ctx(&pm, true, true, false), ctx(&ops, false, true, false)];
    let got = route(&top(room()), &Sender::Agent(pm.clone()), &contexts);
    assert_eq!(got, vec![delivery(ops, Addressed::Broadcast, Wake::Now)]);
}

#[test]
fn a_thread_reaches_only_the_members_in_it() {
    let (pm, ops) = (pm(), ops());
    let contexts = [ctx(&pm, false, false, true), ctx(&ops, false, false, false)];
    let got = route(&reply(room(), 7), &operator(), &contexts);
    assert_eq!(got, vec![delivery(pm, Addressed::Thread, Wake::Now)]);
}

#[test]
fn a_top_level_room_message_is_ambient_and_deferred() {
    let pm = pm();
    let contexts = [ctx(&pm, false, false, false)];
    let got = route(&top(room()), &operator(), &contexts);
    assert_eq!(got, vec![delivery(pm, Addressed::Ambient, Wake::Defer)]);
}

#[test]
fn a_member_of_no_thread_gets_nothing_from_one() {
    let pm = pm();
    let got = room_delivery(&operator(), true, ctx(&pm, false, false, false));
    assert_eq!(got, None);
}

#[test]
fn every_wire_form_is_named() {
    let forms = [
        (Addressed::Dm, "dm"),
        (Addressed::Mention, "mention"),
        (Addressed::Broadcast, "broadcast"),
        (Addressed::Thread, "thread"),
        (Addressed::Ambient, "ambient"),
    ];
    for (addressed, name) in forms {
        assert_eq!(addressed.as_str(), name);
    }
    assert_eq!(Wake::Now.as_str(), "now");
    assert_eq!(Wake::Defer.as_str(), "defer");
}

#[test]
fn mentions_find_members_and_broadcasts() {
    let members = [pm(), ops()];
    let found = mentions("hi @pm and @ops, @all too", &members);
    assert_eq!(found.agents, vec![pm(), ops()]);
    assert!(found.broadcast);
    assert!(found.mentions(&ops()));
    assert!(!Mentions::default().mentions(&ops()));
}

#[test]
fn a_mention_is_a_whole_word() {
    let members = [pm()];
    assert_eq!(mentions("@pm-x", &members).agents, vec![]);
    assert_eq!(mentions("mail@pm", &members).agents, vec![]);
    assert_eq!(mentions("@pm,", &members).agents, vec![pm()]);
    assert_eq!(mentions("@PM", &members).agents, vec![pm()]);
    assert_eq!(mentions("@unknown", &members).agents, vec![]);
    assert_eq!(mentions("@pm @pm", &members).agents, vec![pm()]);
}

#[test]
fn a_mention_in_code_is_not_a_mention() {
    let members = [pm()];
    assert_eq!(mentions("`@pm`", &members).agents, vec![]);
    assert_eq!(mentions("```\n@pm\n```", &members).agents, vec![]);
    assert_eq!(mentions("a `code` @pm", &members).agents, vec![pm()]);
}

#[test]
fn every_broadcast_word_counts() {
    let members = [pm()];
    assert!(mentions("@all", &members).broadcast);
    assert!(mentions("@everyone", &members).broadcast);
    assert!(!mentions("@here", &members).broadcast);
    assert!(!mentions("@all-hands", &members).broadcast);
}
