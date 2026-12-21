//! kureha#172: a host the relay refused is told to the person by DM only when the model call
//! that tried it failed. A call that still ended ok (the child tried a telemetry host on the
//! side) asks nothing of the person. The bound runs for real, as in `tests/egress.rs`; where
//! the host refuses to make a namespace these tests report themselves as not run, and in CI
//! (`CI` set) that refusal is a failure (`common::namespace_gate`).

mod common;

use kureha::bot::egress::Dial;
use kureha::bot::netns::Bound;
use kureha::bot::{
    Bot, ChildModel, Children, Config, Discord, InteractionRef, Log, Model, ModelError, Outgoing,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::mpsc;

const API: &str = "api.test";
const WATCHDOG: Duration = Duration::from_secs(20);

struct StandIn(mpsc::UnboundedSender<(u64, Outgoing)>);

impl Discord for StandIn {
    async fn send(&self, channel: u64, msg: Outgoing) -> Result<(), String> {
        let _ = self.0.send((channel, msg));
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(&self, _: &InteractionRef, _: Outgoing) -> Result<(), String> {
        Ok(())
    }
}

struct Quiet;
impl Log for Quiet {
    fn line(&self, _: &str) {}
}

struct Silent;
impl Model for Silent {
    async fn ask(&self, _: &Arc<Children>, _: String) -> Result<String, ModelError> {
        Ok("ok".to_string())
    }
}

/// A child that asks the relay for `telemetry.test`, is refused, and then exits with `code`.
fn tries_a_host_then_exits(code: i32) -> Vec<String> {
    let script = format!(
        r#"
import os, socket, sys
host, port = os.environ["HTTPS_PROXY"].rsplit("/", 1)[1].split(":")
s = socket.create_connection((host, int(port)))
s.sendall(b"CONNECT telemetry.test:443 HTTP/1.1\r\nHost: telemetry.test:443\r\n\r\n")
s.recv(64)
print("answer")
sys.exit({code})
"#
    );
    vec!["python3".into(), "-I".into(), "-c".into(), script]
}

fn bound() -> Bound {
    let dial: Dial = Arc::new(|host: String| {
        Box::pin(async move {
            Err::<TcpStream, _>(std::io::Error::other(format!("no dial to {host} here")))
        })
    });
    Bound::for_bot(vec![API.to_string()])
        .unwrap_or_else(|e| panic!("the bound could not be applied here: {e}"))
        .with_dial(dial)
}

fn bot() -> (
    Bot<StandIn, Silent>,
    mpsc::UnboundedReceiver<(u64, Outgoing)>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let bot = Bot::new(
        Config {
            person: 7,
            defer_after: Duration::from_secs(3),
            stop_limit: Duration::from_secs(5),
        },
        Arc::new(StandIn(tx)),
        Silent,
        Arc::new(Quiet),
    );
    let looper = bot.clone();
    tokio::spawn(async move { looper.egress_loop(vec![API.into()]).await });
    (bot, rx)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_host_on_a_call_that_ended_ok_brings_no_dm() {
    if !common::namespace_gate("a_refused_host_on_a_call_that_ended_ok_brings_no_dm") {
        return;
    }
    let (bot, mut rx) = bot();
    let model = ChildModel::new(tries_a_host_then_exits(0)).with_bound(bound());
    let answer = tokio::time::timeout(WATCHDOG, model.ask(bot.children(), String::new()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(answer, "answer");
    // The refusal is still listed (for the call's own record), but nothing is asked of the person.
    assert_eq!(
        bot.children().refused(),
        [Some("telemetry.test".to_string())]
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(700), rx.recv())
            .await
            .is_err(),
        "a DM about a host followed a call that ended ok"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_host_on_a_call_that_failed_is_still_told_by_dm() {
    if !common::namespace_gate("a_refused_host_on_a_call_that_failed_is_still_told_by_dm") {
        return;
    }
    let (bot, mut rx) = bot();
    let model = ChildModel::new(tries_a_host_then_exits(1)).with_bound(bound());
    let err = tokio::time::timeout(WATCHDOG, model.ask(bot.children(), String::new()))
        .await
        .unwrap()
        .unwrap_err();
    assert!(matches!(err, ModelError::Failed(_)), "{err:?}");
    let (channel, msg) = tokio::time::timeout(WATCHDOG, rx.recv())
        .await
        .expect("no DM about the refused host")
        .unwrap();
    assert_eq!(channel, 1007);
    assert!(msg.text.contains("telemetry.test"), "{}", msg.text);
}
