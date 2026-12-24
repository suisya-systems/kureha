//! kureha#90: a localhost page shows what is pending, what was put off and what was told today.
//! It opens with a one-time token and only for a loopback peer; it reads the record and writes
//! nothing; its fixed texts are in the person's language (Japanese).

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::page::{self, Tokens};
use kureha::store;
use rusqlite::Connection;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;

const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const REMOTE: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7));

fn now() -> Timestamp {
    "2026-05-02T03:00:00Z".parse().unwrap()
}

fn get(token: Option<&str>) -> String {
    match token {
        Some(t) => format!("GET /?t={t} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"),
        None => "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".to_string(),
    }
}

/// A database holding one pending entry, one put off, one gone, and notices sent yesterday and
/// today (UTC zone).
fn record(dir: &tempdir::Dir) -> PathBuf {
    let db = dir.path().join("kureha.db");
    let conn = store::open(&db).unwrap();
    for (id, src, task, project, rec) in [
        (1, 11, "task-pending", "projA", "yes, merge it"),
        (2, 12, "task-later", "projB", "wait"),
        (3, 13, "task-gone", "projC", "no"),
    ] {
        conn.execute(
            "INSERT INTO observation (id, source_id, version, part, task_id, project, \
             recommended_answer, observed_at) VALUES (?1, ?2, 'v1', 'answer', ?3, ?4, ?5, \
             '2026-05-01T00:00:00Z')",
            rusqlite::params![id, src, task, project, rec],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO present (source_id, observation_id) VALUES (11, 1), (12, 2)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO promise (observation_id, review_at, state, made_by, interaction) \
         VALUES (2, '2026-05-03T00:00:00Z', 'waiting', 'person', 1)",
        [],
    )
    .unwrap();
    for (state, body, at) in [
        ("sent", "told today <b>x</b>", "2026-05-02T01:00:00Z"),
        ("sent", "told yesterday", "2026-05-01T01:00:00Z"),
        ("queued", "not sent yet", "2026-05-02T02:00:00Z"),
    ] {
        let sent = (state == "sent").then_some(at);
        conn.execute(
            "INSERT INTO notice (state, body, created_at, sent_at) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![state, body, at, sent],
        )
        .unwrap();
    }
    db
}

mod tempdir {
    pub struct Dir(std::path::PathBuf);
    impl Dir {
        pub fn new(name: &str) -> Dir {
            let p = std::env::temp_dir().join(format!("kureha-page-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
        pub fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn counts(db: &PathBuf) -> Vec<i64> {
    let conn = Connection::open(db).unwrap();
    ["event", "promise", "notice", "observation", "present"]
        .iter()
        .map(|t| {
            conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))
                .unwrap()
        })
        .collect()
}

#[test]
fn request_without_the_token_is_refused() {
    let dir = tempdir::Dir::new("none");
    let db = record(&dir);
    let tokens = Tokens::new();
    let valid = tokens.issue();
    let zone = TimeZone::UTC;

    let none = page::respond(&db, &tokens, LOCAL, &get(None), now(), &zone);
    assert_eq!(none.status, 403);
    let wrong = page::respond(&db, &tokens, LOCAL, &get(Some("nope")), now(), &zone);
    assert_eq!(wrong.status, 403);
    for refused in [&none, &wrong] {
        assert!(
            !refused.body.contains("task-pending"),
            "a refusal shows no record"
        );
    }
    // The refusals did not spend the valid token.
    let ok = page::respond(&db, &tokens, LOCAL, &get(Some(&valid)), now(), &zone);
    assert_eq!(ok.status, 200);
}

#[test]
fn a_used_token_is_refused() {
    let dir = tempdir::Dir::new("used");
    let db = record(&dir);
    let tokens = Tokens::new();
    let t = tokens.issue();
    let zone = TimeZone::UTC;
    assert_eq!(
        page::respond(&db, &tokens, LOCAL, &get(Some(&t)), now(), &zone).status,
        200
    );
    assert_eq!(
        page::respond(&db, &tokens, LOCAL, &get(Some(&t)), now(), &zone).status,
        403
    );
    assert_ne!(tokens.issue(), tokens.issue(), "each token is new");
}

#[test]
fn a_non_loopback_peer_is_refused_and_keeps_the_token() {
    let dir = tempdir::Dir::new("remote");
    let db = record(&dir);
    let tokens = Tokens::new();
    let t = tokens.issue();
    let zone = TimeZone::UTC;
    let r = page::respond(&db, &tokens, REMOTE, &get(Some(&t)), now(), &zone);
    assert_eq!(r.status, 403);
    assert!(!r.body.contains("task-pending"));
    assert_eq!(
        page::respond(&db, &tokens, LOCAL, &get(Some(&t)), now(), &zone).status,
        200
    );
}

#[test]
fn the_page_shows_pending_put_off_and_told_today_in_japanese_and_writes_nothing() {
    let dir = tempdir::Dir::new("show");
    let db = record(&dir);
    let before = counts(&db);
    let tokens = Tokens::new();
    let t = tokens.issue();
    let r = page::respond(&db, &tokens, LOCAL, &get(Some(&t)), now(), &TimeZone::UTC);
    assert_eq!(r.status, 200);
    let body = r.body;
    assert!(body.contains("lang=\"ja\""));
    for heading in ["判断待ち", "後回し", "今日お伝えしたこと"] {
        assert!(body.contains(heading), "{heading}");
    }
    assert!(body.contains("task-pending") && body.contains("yes, merge it"));
    assert!(body.contains("task-later") && body.contains("2026-05-03"));
    assert!(
        !body.contains("task-gone"),
        "an entry no longer present is not shown"
    );
    // Pending is what is not put off: the put-off entry is listed under its own heading only.
    assert_eq!(body.matches("task-later").count(), 1);
    assert!(
        body.contains("told today &lt;b&gt;x&lt;/b&gt;"),
        "text is escaped"
    );
    assert!(!body.contains("told yesterday") && !body.contains("not sent yet"));
    assert_eq!(counts(&db), before, "the page changed the record");
}

#[test]
fn a_method_other_than_get_is_refused() {
    let dir = tempdir::Dir::new("post");
    let db = record(&dir);
    let tokens = Tokens::new();
    let t = tokens.issue();
    let req = format!("POST /?t={t} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    let r = page::respond(&db, &tokens, LOCAL, &req, now(), &TimeZone::UTC);
    assert_eq!(r.status, 405);
}

#[tokio::test]
async fn served_over_loopback_the_token_opens_the_page_once() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempdir::Dir::new("tcp");
    let db = record(&dir);
    let listener = page::bind().await.unwrap();
    let addr = listener.local_addr().unwrap();
    assert!(addr.ip().is_loopback());
    let tokens = std::sync::Arc::new(Tokens::new());
    let t = tokens.issue();
    tokio::spawn(page::serve(listener, db, tokens, TimeZone::UTC));
    let fetch = |req: String| async move {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        out
    };
    assert!(fetch(get(None)).await.starts_with("HTTP/1.1 403"));
    assert!(fetch(get(Some(&t))).await.starts_with("HTTP/1.1 200"));
    assert!(fetch(get(Some(&t))).await.starts_with("HTTP/1.1 403"));
}
