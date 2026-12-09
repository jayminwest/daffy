//! The `slack` feature against a fake Slack and a fake `daffy-exe-api`
//! (`fleetd/slack.md`, "Tests").

mod fake;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use daffy_core::fleet::SOURCE_VM;
use daffy_core::slack::sign;
use daffy_core::{Clock, FakeClock};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use self::fake::{FakeExe, FakeSlack, bot, bot_token, signing_secret};
use super::{options, unused_port};
use crate::{Fleetd, features};

/// One op on fleetd's socket.
async fn op(socket: &Path, req: Value) -> Value {
    let stream = UnixStream::connect(socket).await.unwrap();
    let (read, mut write) = stream.into_split();
    write.write_all(format!("{req}\n").as_bytes()).await.unwrap();
    let line = BufReader::new(read).lines().next_line().await.unwrap().unwrap();
    serde_json::from_str(&line).unwrap()
}

struct World {
    fleetd: Fleetd,
    clock: Arc<FakeClock>,
    slack: FakeSlack,
    exe: FakeExe,
    http: reqwest::Client,
    /// The options to start fleetd again with.
    urls: (SocketAddr, String, String),
    dir: tempfile::TempDir,
}

impl World {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (slack, slack_url) = FakeSlack::start("fake-refresh-0").await;
        let (exe, exe_url) = FakeExe::start().await;
        let clock = Arc::new(FakeClock::default());
        let public: SocketAddr = format!("127.0.0.1:{}", unused_port()).parse().unwrap();
        let urls = (public, slack_url, exe_url);
        let fleetd = Self::start(dir.path(), &clock, &urls).await;
        let http = reqwest::Client::new();
        Self { fleetd, clock, slack, exe, http, urls, dir }
    }

    async fn start(
        dir: &Path,
        clock: &Arc<FakeClock>,
        (public, slack_url, exe_url): &(SocketAddr, String, String),
    ) -> Fleetd {
        let mut o = options(dir, clock, features::FEATURES);
        o.public_listen = *public;
        o.settings.public_url = format!("http://{public}");
        o.settings.slack_url.clone_from(slack_url);
        o.settings.exe_api_url.clone_from(exe_url);
        crate::start(o).await.unwrap()
    }

    /// Stops fleetd and starts it again on the same data and ports.
    async fn restart(self) -> Self {
        self.fleetd.stop().await;
        let fleetd = Self::start(self.dir.path(), &self.clock, &self.urls).await;
        Self { fleetd, ..self }
    }

    async fn op(&self, req: Value) -> Value {
        op(self.fleetd.socket(), req).await
    }

    /// `daffy def add <agent>`.
    async fn def(&self, agent: &str) {
        let text = format!(
            "name = \"{agent}\"\nidentity = \"i\"\nmodel = \"m\"\nprovider.upstream = \"x\"\n"
        );
        let added = self.op(json!({"op": "def_add", "agent": agent, "text": text})).await;
        assert_eq!(added["added"], true, "{added}");
    }

    /// `daffy slack add <agent>` and the operator's click: answers what
    /// `slack_wait` answered.
    async fn add(&self, agent: &str) -> Value {
        let added = self.op(json!({"op": "slack_add", "agent": agent})).await;
        let Some(url) = added["url"].as_str() else { return added };
        let socket = self.fleetd.socket().to_owned();
        let waiting = tokio::spawn(op_owned(socket, json!({"op": "slack_wait", "agent": agent})));
        tokio::task::yield_now().await;
        let page = self.http.get(url).send().await.unwrap();
        let (status, text) = (page.status().as_u16(), page.text().await.unwrap());
        let waited = waiting.await.unwrap();
        assert_eq!(status == 200, waited["message"].is_string(), "{text} / {waited}");
        waited
    }

    /// Slack posts `body` for app `n` of `agent`, signed `secs` ago.
    async fn post(&self, agent: &str, n: usize, body: &Value, secs: i64) -> u16 {
        let body = body.to_string();
        let ts = (self.clock.now().0 / 1000 - secs).to_string();
        let sig = sign(&signing_secret(n), &ts, body.as_bytes());
        let url = format!("http://{}/slack/events/{agent}", self.fleetd.public_addr());
        let res = self
            .http
            .post(url)
            .header("x-slack-request-timestamp", ts)
            .header("x-slack-signature", sig)
            .body(body)
            .send()
            .await
            .unwrap();
        res.status().as_u16()
    }

    /// `agent`'s inbound items, without an ack.
    async fn poll(&self, agent: &str) -> Value {
        let url = format!("http://{}/v1/inbound?wait=0", self.fleetd.agent_addr());
        let res = self.http.get(url).header(SOURCE_VM, agent).send().await.unwrap();
        if res.status() == 204 {
            return json!({"items": []});
        }
        body(res).await
    }

    async fn ack(&self, agent: &str, ids: &[i64]) -> Value {
        let url = format!("http://{}/v1/inbound/ack", self.fleetd.agent_addr());
        let res =
            self.http.post(url).header(SOURCE_VM, agent).body(json!({"ids": ids}).to_string());
        body(res.header("content-type", "application/json").send().await.unwrap()).await
    }
}

async fn body(res: reqwest::Response) -> Value {
    serde_json::from_str(&res.text().await.unwrap()).unwrap()
}

async fn op_owned(socket: std::path::PathBuf, req: Value) -> Value {
    op(&socket, req).await
}

fn callback(id: &str, event: &Value) -> Value {
    json!({"type": "event_callback", "event_id": id, "event": event})
}

fn message(text: &str, ts: &str) -> Value {
    json!({"type": "message", "channel": "C1", "channel_type": "channel", "user": "UOP",
           "text": text, "ts": ts})
}

fn texts(batch: &Value) -> Vec<String> {
    let items = batch["items"].as_array().unwrap();
    items.iter().map(|i| i["event"]["text"].as_str().unwrap().to_owned()).collect()
}

/// a and b, each with a registered app: app 1 is a's, app 2 is b's.
async fn two_agents() -> World {
    let w = World::new().await;
    assert_eq!(
        w.op(json!({"op": "slack_config_token", "token": "fake-refresh-0"})).await,
        json!({})
    );
    for agent in ["a", "b"] {
        w.def(agent).await;
        assert!(w.add(agent).await["message"].is_string());
    }
    w
}

#[tokio::test(flavor = "multi_thread")]
async fn adding_an_agent_registers_its_bot_token_in_exe_dev_and_nowhere_else() {
    let w = World::new().await;
    let unknown = w.op(json!({"op": "slack_add", "agent": "a"})).await;
    assert_eq!(unknown["code"], "not_found", "{unknown}");
    w.def("a").await;
    let no_token = w.op(json!({"op": "slack_add", "agent": "a"})).await;
    assert_eq!(no_token["code"], "config", "{no_token}");
    w.op(json!({"op": "slack_config_token", "token": "fake-refresh-0"})).await;
    let done = w.add("a").await;
    assert_eq!(done["message"], "slack-a registered. Invite @a to a conversation with /invite.");
    // Slack checked request_url while the app did not exist yet.
    assert_eq!(w.slack.0.lock().unwrap().challenges, ["fake-challenge"]);
    let commands = w.exe.0.lock().unwrap().commands.clone();
    let want =
        format!("integrations add slack --name slack-a --bot-token={} --attach vm:a", bot_token(1));
    assert_eq!(commands, [want]);
    // A second add: no second app, no link; the manifest is updated.
    let again = w.op(json!({"op": "slack_add", "agent": "a"})).await;
    assert_eq!(again["state"], "registered", "{again}");
    assert_eq!(again["message"], "slack-a manifest updated.");
    assert!(again.get("url").is_none(), "{again}");
    assert_eq!(w.slack.0.lock().unwrap().apps.len(), 1);
    assert_eq!(w.slack.0.lock().unwrap().updates, 1);
    let status = w.op(json!({"op": "slack_status"})).await;
    let app = &status["apps"][0];
    assert_eq!((app["agent"].as_str(), app["state"].as_str()), (Some("a"), Some("registered")));
    assert_eq!(app["bot_user_id"], bot(1));
    assert!(app.get("signing_secret").is_none() && app.get("client_secret").is_none());
    let data = w.fleetd.fleet().data().to_owned();
    w.fleetd.stop().await;
    for f in std::fs::read_dir(data).unwrap() {
        let bytes = std::fs::read(f.unwrap().path()).unwrap_or_default();
        assert!(!bytes.windows(5).any(|b| b == b"xoxb-"), "a bot token on disk");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_used_configuration_token_fails_add_with_the_way_to_fix_it() {
    let w = World::new().await;
    w.op(json!({"op": "slack_config_token", "token": "fake-refresh-0"})).await;
    // Someone else rotated it: fleetd's stored refresh token is used.
    w.slack.0.lock().unwrap().refresh = "fake-refresh-other".into();
    w.def("a").await;
    let failed = w.op(json!({"op": "slack_add", "agent": "a"})).await;
    assert_eq!(failed["code"], "config");
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .starts_with("the Slack configuration token is no longer valid")
    );
    let bad = w.op(json!({"op": "slack_config_token", "token": "fake-wrong"})).await;
    assert_eq!(bad["code"], "config", "{bad}");
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_exe_dev_refusal_keeps_the_app_installed_and_the_next_add_finishes() {
    let w = World::new().await;
    w.op(json!({"op": "slack_config_token", "token": "fake-refresh-0"})).await;
    w.exe.0.lock().unwrap().refuse = true;
    w.def("a").await;
    let failed = w.add("a").await;
    assert_eq!(failed["code"], "unavailable", "{failed}");
    assert!(failed["error"].as_str().unwrap().contains("command not allowed by token"));
    assert!(!failed["error"].as_str().unwrap().contains("xoxb-"));
    let hint = "run daffy slack add a again after the daffy-exe-api token allows integrations add.";
    assert_eq!(failed["hint"], hint);
    let status = w.op(json!({"op": "slack_status"})).await;
    assert_eq!(status["apps"][0]["state"], "installed");
    w.exe.0.lock().unwrap().refuse = false;
    assert!(w.add("a").await["message"].is_string());
    assert_eq!(w.slack.0.lock().unwrap().apps.len(), 1, "the same app, installed again");
    // A used link does not install twice.
    let url = format!("http://{}/slack/oauth?code=x&state=used", w.fleetd.public_addr());
    assert_eq!(w.http.get(url).send().await.unwrap().status(), 400);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_signed_fresh_events_for_a_known_app_reach_a_queue() {
    let w = two_agents().await;
    let e = callback("Ev1", &message("hi <@UBOT1>", "1.1"));
    assert_eq!(w.post("nobody", 1, &e, 0).await, 404);
    assert_eq!(w.poll("nobody").await["code"], "not_found");
    assert_eq!(w.post("a", 2, &e, 0).await, 401, "b's secret");
    assert_eq!(w.post("a", 1, &e, 6 * 60).await, 401, "6 min old");
    let status = w.op(json!({"op": "slack_status"})).await;
    assert_eq!(status["apps"][0]["bad_signatures"], 2);
    assert_eq!(w.poll("a").await["items"], json!([]));
    let verify = json!({"type": "url_verification", "challenge": "c"});
    assert_eq!(w.post("a", 1, &verify, 0).await, 200);
    // A Slack retry of one event: one row.
    assert_eq!(w.post("a", 1, &e, 0).await, 200);
    assert_eq!(w.post("a", 1, &e, 0).await, 200);
    assert_eq!(texts(&w.poll("a").await), ["hi <@UBOT1>"]);
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn each_agent_gets_what_addresses_it_and_keeps_it_until_its_ack() {
    let w = two_agents().await;
    // Slack sends each event once per app in the conversation.
    let both = async |id: &str, event: Value| {
        let e = callback(id, &event);
        assert_eq!(w.post("a", 1, &e, 0).await, 200);
        assert_eq!(w.post("b", 2, &e, 0).await, 200);
    };
    both("Ev1", message("<@UBOT1> build it", "1.1")).await;
    both("Ev2", message("<!here> standup", "1.2")).await;
    // a's own message starts a thread; a reply in it is a's only.
    let mut own = message("on it", "1.3");
    own["user"] = bot(1).into();
    both("Ev3", own).await;
    let mut reply = message("thanks", "1.4");
    reply["thread_ts"] = "1.3".into();
    both("Ev4", reply).await;
    both("Ev5", message("lunch?", "1.5")).await;

    let a = w.poll("a").await;
    assert_eq!(texts(&a), ["<@UBOT1> build it", "<!here> standup", "thanks", "lunch?"]);
    let addressed: Vec<_> =
        a["items"].as_array().unwrap().iter().map(|i| i["event"]["addressed"].clone()).collect();
    assert_eq!(addressed, ["mention", "broadcast", "thread", "ambient"]);
    assert_eq!(a["agents"], json!({bot(1): "a", bot(2): "b"}));
    // b reads the top level of the room, and not a's thread.
    let b = texts(&w.poll("b").await);
    assert_eq!(b, ["<@UBOT1> build it", "<!here> standup", "on it", "lunch?"]);

    // agentd crashed before its ack: the next poll has the rows again.
    let ids: Vec<i64> =
        a["items"].as_array().unwrap().iter().map(|i| i["id"].as_i64().unwrap()).collect();
    assert_eq!(w.poll("a").await["items"], a["items"]);
    // b cannot ack a's rows.
    assert_eq!(w.ack("b", &ids).await, json!({"acked": 0}));
    assert_eq!(w.ack("a", &ids).await, json!({"acked": 4}));
    assert_eq!(w.poll("a").await["items"], json!([]));
    let status = w.op(json!({"op": "slack_status"})).await;
    assert_eq!(
        (status["apps"][0]["queue"].as_u64(), status["apps"][1]["queue"].as_u64()),
        (Some(0), Some(4))
    );
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_poll_answers_when_an_event_arrives() {
    let w = Arc::new(two_agents().await);
    let other = w.clone();
    let polled = tokio::spawn(async move {
        let url = format!("http://{}/v1/inbound?wait=30", other.fleetd.agent_addr());
        let res = other.http.get(url).header(SOURCE_VM, "a").send().await.unwrap();
        body(res).await
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(w.post("a", 1, &callback("Ev1", &message("<@UBOT1> hi", "1.1")), 0).await, 200);
    let got =
        tokio::time::timeout(std::time::Duration::from_secs(10), polled).await.unwrap().unwrap();
    assert_eq!(texts(&got), ["<@UBOT1> hi"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn ten_bad_signatures_in_10_min_are_one_slack_bad_signature_alert() {
    let w = two_agents().await;
    let e = callback("Ev1", &message("hi", "1.1"));
    for _ in 0..12 {
        assert_eq!(w.post("a", 2, &e, 0).await, 401);
    }
    let alerts = w.op(json!({"op": "fleet_alerts"})).await;
    let rows = alerts["alerts"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{alerts}");
    assert_eq!(
        (rows[0]["agent"].as_str(), rows[0]["code"].as_str()),
        (Some("a"), Some("slack_bad_signature"))
    );
    assert!(
        rows[0]["text"]
            .as_str()
            .unwrap()
            .starts_with("10 Slack requests for a had a bad signature")
    );
    w.fleetd.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_keeps_the_install_link_and_the_outcome_for_slack_wait() {
    let w = World::new().await;
    w.op(json!({"op": "slack_config_token", "token": "fake-refresh-0"})).await;
    w.exe.0.lock().unwrap().refuse = true;
    w.def("a").await;
    let added = w.op(json!({"op": "slack_add", "agent": "a"})).await;
    let url = added["url"].as_str().unwrap().to_owned();
    let w = w.restart().await;
    // The link still works: Slack installs, and exe.dev refuses the token.
    assert_eq!(w.http.get(&url).send().await.unwrap().status(), 502);
    let w = w.restart().await;
    let waited = w.op(json!({"op": "slack_wait", "agent": "a"})).await;
    assert_eq!(waited["code"], "unavailable", "{waited}");
    assert!(waited["hint"].as_str().unwrap().contains("daffy slack add a again"));
    // The used link does not work after a restart either.
    assert_eq!(w.http.get(&url).send().await.unwrap().status(), 400);
    w.fleetd.stop().await;
}
