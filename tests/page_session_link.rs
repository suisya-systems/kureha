//! kureha#133: a fresh link opened inside an existing session is spent by that open.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::page::{self, Tokens};
use kureha::store;
use std::net::{IpAddr, Ipv4Addr};

const LOCAL: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

#[test]
fn a_fresh_link_opened_in_a_session_is_spent() {
    let d = std::env::temp_dir().join(format!("kureha-page-link-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let db = d.join("kureha.db");
    store::open(&db).unwrap();
    let tokens = Tokens::new();
    let zone = TimeZone::UTC;
    let now: Timestamp = "2026-05-02T03:00:00Z".parse().unwrap();
    let req = |t: &str, c: Option<&str>| {
        let c = c.map_or(String::new(), |c| format!("Cookie: kureha_page={c}\r\n"));
        format!("GET /?t={t} HTTP/1.1\r\nHost: 127.0.0.1\r\n{c}\r\n")
    };
    let a = tokens.issue();
    let (_, session) = page::respond_session(&db, &tokens, LOCAL, &req(&a, None), now, &zone);
    let session = session.unwrap();
    let b = tokens.issue();
    let (opened, new_session) =
        page::respond_session(&db, &tokens, LOCAL, &req(&b, Some(&session)), now, &zone);
    assert_eq!(opened.status, 200);
    assert!(new_session.is_some(), "the fresh link opened a session");
    let reuse = page::respond(&db, &tokens, LOCAL, &req(&b, None), now, &zone);
    assert_eq!(reuse.status, 403, "the fresh link is single use");
    let _ = std::fs::remove_dir_all(&d);
}
