//! kureha#97: a send goes to a dry-run sender that writes it to the record with its number, and no
//! other sender, mail path or outside post is compiled in. The only network the crate holds is the
//! Discord DM to the person (`src/bot/discord.rs`) and the model child's way out: the relay in the
//! bot (`src/bot/egress.rs`, kureha#155) that carries the child's tunnel to the model provider's
//! API host alone; and `kureha doctor`'s question to a page port on the loopback
//! (`src/port_probe.rs`, kureha#261).

use jiff::Timestamp;
use kureha::bot::sender::{DryRunSender, Outgoing, Sender, list_sends};
use kureha::store;
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};

fn fresh_db(name: &str) -> Connection {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("sender-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    store::open(&dir.join("kureha.db")).unwrap()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Code a send to an outside service would need: a socket, an HTTP or mail client, a mail
/// command. Matched on the source text of every file of `src/` but the Discord bot's own.
const NETWORK_WORDS: &[&str] = &[
    "std::net",
    "tokio::net",
    "TcpStream",
    "UdpSocket",
    "reqwest",
    "hyper",
    "ureq",
    "lettre",
    "smtp",
    "imap",
    "sendmail",
    "webhook",
    "curl",
    "serenity::",
    "Http::new",
];

#[test]
fn crate_holds_no_network_send_path() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));

    // One implementation of the sender interface, and it is the dry-run one.
    let mut files = Vec::new();
    rust_files(&root.join("src"), &mut files);
    let mut impls = Vec::new();
    for f in &files {
        for line in std::fs::read_to_string(f).unwrap().lines() {
            if line.trim_start().starts_with("impl") && line.contains(" Sender for ") {
                impls.push(line.trim().to_string());
            }
        }
    }
    assert_eq!(
        impls,
        vec!["impl Sender for DryRunSender {".to_string()],
        "the sender interface has more than the dry-run implementation"
    );

    // Outside the Discord bot's own file, no source names network code. The localhost page
    // (kureha#90) only listens: it may name `std::net` (addresses) and `tokio::net` (its
    // listener), and no other network word, nor `connect` or `client`.
    let discord = root.join("src/bot/discord.rs");
    let page = root.join("src/page.rs");
    let egress = root.join("src/bot/egress.rs");
    let probe = root.join("src/port_probe.rs");
    for f in files.iter().filter(|f| **f != discord) {
        let mut text = std::fs::read_to_string(f).unwrap();
        if *f == page {
            for word in ["connect", "client"] {
                assert!(
                    !text.contains(word),
                    "{} names `{word}`: the page may only listen",
                    f.display()
                );
            }
            text = text.replace("std::net", "").replace("tokio::net", "");
        }
        // The model child's relay (kureha#155) accepts on the listener the child made in its own
        // network namespace and dials the provider's API host: it may name `std::net`,
        // `tokio::net` and `TcpStream`, dials in exactly one place, and binds no socket itself.
        if *f == egress {
            assert_eq!(
                text.matches("TcpStream::connect").count(),
                1,
                "{} dials in more than one place",
                f.display()
            );
            for word in ["bind", "UdpSocket", "lookup_host"] {
                assert!(
                    !text.contains(word),
                    "{} names `{word}`: the relay only dials the API host",
                    f.display()
                );
            }
            text = text
                .replace("std::net", "")
                .replace("tokio::net", "")
                .replace("TcpStream", "");
        }
        // `kureha doctor`'s question to a taken page port (kureha#261): it may name `std::net`
        // and `TcpStream`, dials in exactly one place, an address it builds from a port alone on
        // the loopback, and listens nowhere.
        if *f == probe {
            for (word, what) in [
                ("TcpStream::connect", "dials"),
                ("SocketAddr::from(", "makes an address"),
                ("Ipv4Addr::LOCALHOST", "names the loopback"),
            ] {
                assert_eq!(
                    text.matches(word).count(),
                    1,
                    "{} {what} in more than one place or not at all",
                    f.display()
                );
            }
            for word in [
                "TcpListener",
                "bind",
                "UdpSocket",
                "lookup_host",
                "ToSocketAddrs",
                "to_socket_addrs",
                "parse",
            ] {
                assert!(
                    !text.contains(word),
                    "{} names `{word}`: it only asks a port of the loopback",
                    f.display()
                );
            }
            text = text.replace("std::net", "").replace("TcpStream", "");
        }
        for word in NETWORK_WORDS {
            assert!(
                !text.contains(word),
                "{} names `{word}`: a network path outside src/bot/discord.rs",
                f.display()
            );
        }
    }

    // The only crates that could reach the network are the Discord client's.
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let deps: Vec<&str> = manifest
        .lines()
        .skip_while(|l| l.trim() != "[dependencies]")
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .filter_map(|l| l.split('=').next())
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .collect();
    assert_eq!(
        deps,
        [
            "jiff",
            "rusqlite",
            "serde",
            "serde_json",
            "libc",
            "tokio",
            "serenity",
            "schemars",
            "encoding_rs",
            "ring"
        ],
        "a dependency was added: check it holds no way to send"
    );

    // The Discord client is built with its HTTP part only for the DM: no webhook, no voice.
    assert!(
        !manifest.contains("\"voice\"") && !manifest.contains("webhook"),
        "serenity features reach beyond the DM"
    );
}

fn approve(conn: &Connection, body: &str) -> i64 {
    conn.execute(
        "INSERT INTO approval (account, draft_id, body, recipients, source_version, by, at)
         VALUES (1, 1, ?1, '[\"a@example.com\"]', 'v1', 'discord_button', '2026-12-20T09:00:00Z')",
        params![body],
    )
    .unwrap();
    conn.last_insert_rowid()
}

fn outgoing(approval_id: i64, at: &str) -> Outgoing {
    Outgoing {
        account: 1,
        approval_id,
        kind: "mail_reply".into(),
        connector: "mail".into(),
        operation: "reply".into(),
        at: at.parse::<Timestamp>().unwrap(),
    }
}

#[test]
fn the_dry_run_sender_writes_each_send_with_its_number() {
    let conn = fresh_db("numbers");
    let a = approve(&conn, "Thanks, Friday works.");
    let b = approve(&conn, "Second.");

    let first = DryRunSender
        .send(&conn, &outgoing(a, "2026-12-20T09:01:00Z"))
        .unwrap();
    let second = DryRunSender
        .send(&conn, &outgoing(b, "2026-12-20T09:02:00Z"))
        .unwrap();
    assert_eq!((first, second), (1, 2));

    let (state, result, kind): (String, String, String) = conn
        .query_row(
            "SELECT state, result, kind FROM send WHERE number = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(state, "sent");
    assert_eq!(result, "dry-run");
    assert_eq!(kind, "mail_reply");
}

#[test]
fn a_send_with_no_approval_is_refused_and_writes_nothing() {
    let conn = fresh_db("noapproval");
    assert!(
        DryRunSender
            .send(&conn, &outgoing(99, "2026-12-20T09:01:00Z"))
            .is_err()
    );
    let n: i64 = conn
        .query_row("SELECT count(*) FROM send", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}

#[test]
fn the_person_can_list_what_the_dry_run_sender_wrote() {
    let conn = fresh_db("list");
    assert!(list_sends(&conn).unwrap().contains("まだありません"));

    let a = approve(&conn, "Thanks, Friday works.");
    DryRunSender
        .send(&conn, &outgoing(a, "2026-12-20T09:01:00Z"))
        .unwrap();
    let text = list_sends(&conn).unwrap();
    assert!(text.contains("#1"), "{text}");
    assert!(text.contains("a@example.com"), "{text}");
    assert!(text.contains("Thanks, Friday works."), "{text}");
    assert!(text.contains("実際には送っていません"), "{text}");
}
