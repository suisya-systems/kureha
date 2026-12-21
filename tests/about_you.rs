//! kureha#94: the AI proposes "about you" rows; one becomes real only when the person confirms it
//! on the page. Only confirmed rows reach a prompt, and no model output can confirm a row.

use jiff::Timestamp;
use jiff::tz::TimeZone;
use kureha::bot::about_you::{self, Tokens};
use kureha::store;
use rusqlite::Connection;
use std::path::{Path, PathBuf};

/// Whether the peer is on the loopback interface.
const LOCAL: bool = true;
const REMOTE: bool = false;

fn now() -> Timestamp {
    "2026-05-02T03:00:00Z".parse().unwrap()
}

fn db(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("about-you-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("kureha.db");
    store::open(&path).unwrap();
    path
}

fn get(token: &str) -> String {
    format!("GET /?t={token} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\n\r\n")
}

fn post(body: &str) -> String {
    format!(
        "POST /confirm HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// The `n=` nonce of the form for row `id` in a page body.
fn nonce_for(page: &str, id: i64) -> String {
    nonce_in(page, "confirm", id)
}

/// The nonce of the form posting to `/<action>` for row `id`.
fn nonce_in(page: &str, action: &str, id: i64) -> String {
    let form = format!("action=\"/{action}\"");
    let marker = format!("name=\"id\" value=\"{id}\"");
    let at = page
        .match_indices(&form)
        .map(|(i, _)| i)
        .find(|&i| {
            let end = page[i..].find("</form>").map_or(page.len(), |e| i + e);
            page[i..end].contains(&marker)
        })
        .expect("a form for the row");
    let rest = &page[at..];
    let n = rest.find("name=\"n\" value=\"").expect("a nonce") + "name=\"n\" value=\"".len();
    rest[n..].split('"').next().unwrap().to_string()
}

fn rows(path: &PathBuf) -> Vec<(i64, String, Option<String>, String)> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT id, state, confirmed_at, proposed_by FROM about_you ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn respond(path: &Path, tokens: &Tokens, peer: bool, request: &str) -> kureha::bot::page::Response {
    about_you::respond(path, tokens, peer, request, now(), &TimeZone::UTC)
}

#[test]
fn unconfirmed_row_never_reaches_a_prompt() {
    let path = db("prompt");
    let conn = Connection::open(&path).unwrap();
    let a = about_you::propose(&conn, "likes short answers", now()).unwrap();
    let b = about_you::propose(&conn, "works Tuesday to Saturday", now()).unwrap();
    assert_ne!(a, b);
    assert_eq!(about_you::prompt_section(&conn).unwrap(), "");

    // Confirm one on the page; only it reaches the prompt.
    let tokens = Tokens::new();
    let page = respond(&path, &tokens, LOCAL, &get(&tokens.issue()));
    assert_eq!(page.status, 200);
    let n = nonce_for(&page.body, a);
    let done = respond(&path, &tokens, LOCAL, &post(&format!("id={a}&n={n}")));
    assert_eq!(done.status, 200);

    let section = about_you::prompt_section(&conn).unwrap();
    assert!(section.contains("likes short answers"));
    assert!(!section.contains("Tuesday"));
    let rows = rows(&path);
    assert_eq!(rows[0].1, "confirmed");
    assert_eq!(rows[0].2.as_deref(), Some("2026-05-02T03:00:00Z"));
    assert_eq!(rows[1].1, "proposed");
    assert_eq!(rows[1].2, None);
}

#[test]
fn the_partner_proposes_and_it_is_stored_as_a_proposal() {
    let path = db("propose");
    let conn = Connection::open(&path).unwrap();
    let out = r#"[{"body":"prefers mornings"},{"body":"  "}]"#;
    let read = about_you::read_proposals(out).unwrap();
    let ids = about_you::propose_all(&conn, &read, now()).unwrap();
    assert_eq!(ids.len(), 1, "a blank proposal is dropped");
    let rows = rows(&path);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, "proposed");
    assert_eq!(rows[0].2, None);
    assert_eq!(rows[0].3, "ai");
}

#[test]
fn a_model_output_cannot_confirm_a_row() {
    // The port has one field: any other one, such as a state or a date, is refused whole.
    for out in [
        r#"[{"body":"x","state":"confirmed"}]"#,
        r#"[{"body":"x","confirmed_at":"2026-05-02T00:00:00Z"}]"#,
        r#"[{"body":"x","proposed_by":"person"}]"#,
        r#"[{"id":1}]"#,
    ] {
        assert!(about_you::read_proposals(out).is_err(), "{out}");
    }
    let path = db("noconfirm");
    let conn = Connection::open(&path).unwrap();
    let id = about_you::propose(&conn, "x", now()).unwrap();
    // Nothing the program reads back from a model is a nonce or a confirmation.
    let tokens = Tokens::new();
    let forged = respond(&path, &tokens, LOCAL, &post(&format!("id={id}&n=guess")));
    assert_eq!(forged.status, 403);
    assert_eq!(rows(&path)[0].1, "proposed");
}

#[test]
fn the_page_needs_the_token_and_a_loopback_peer() {
    let path = db("page");
    let conn = Connection::open(&path).unwrap();
    about_you::propose(&conn, "likes <b>short</b> answers", now()).unwrap();
    let tokens = Tokens::new();
    let t = tokens.issue();
    assert_eq!(respond(&path, &tokens, LOCAL, &get("nope")).status, 403);
    assert_eq!(respond(&path, &tokens, REMOTE, &get(&t)).status, 403);
    let ok = respond(&path, &tokens, LOCAL, &get(&t));
    assert_eq!(ok.status, 200);
    assert!(ok.body.contains("likes &lt;b&gt;short&lt;/b&gt; answers"));
    assert!(
        ok.body.contains("確認"),
        "texts are in the person's language"
    );
    assert_eq!(respond(&path, &tokens, LOCAL, &get(&t)).status, 403, "used");
}

#[test]
fn a_confirmation_is_one_use_loopback_and_for_a_proposal() {
    let path = db("once");
    let conn = Connection::open(&path).unwrap();
    let a = about_you::propose(&conn, "a", now()).unwrap();
    let b = about_you::propose(&conn, "b", now()).unwrap();
    let tokens = Tokens::new();
    let page = respond(&path, &tokens, LOCAL, &get(&tokens.issue()));
    let (na, nb) = (nonce_for(&page.body, a), nonce_for(&page.body, b));

    // From elsewhere, with the wrong row's nonce, or by GET: nothing changes.
    let req = post(&format!("id={a}&n={na}"));
    assert_eq!(respond(&path, &tokens, REMOTE, &req).status, 403);
    assert_eq!(
        respond(&path, &tokens, LOCAL, &post(&format!("id={a}&n={nb}"))).status,
        403
    );
    let get_confirm = format!("GET /confirm?id={a}&n={na} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_ne!(respond(&path, &tokens, LOCAL, &get_confirm).status, 200);
    let alien = req.replace("127.0.0.1:4000", "evil.example");
    assert_eq!(respond(&path, &tokens, LOCAL, &alien).status, 403);
    assert!(rows(&path).iter().all(|r| r.1 == "proposed"));

    assert_eq!(respond(&path, &tokens, LOCAL, &req).status, 200);
    assert_eq!(respond(&path, &tokens, LOCAL, &req).status, 403, "used");
    let rows = rows(&path);
    assert_eq!(rows[0].1, "confirmed");
    assert_eq!(rows[1].1, "proposed");
}

fn post_to(path: &str, body: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:4000\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// A db with one confirmed row `a`, and the tokens that confirmed it.
fn confirmed_row(name: &str, body: &str) -> (PathBuf, Tokens, i64) {
    let path = db(name);
    let conn = Connection::open(&path).unwrap();
    let a = about_you::propose(&conn, body, now()).unwrap();
    let tokens = Tokens::new();
    let page = respond(&path, &tokens, LOCAL, &get(&tokens.issue()));
    let n = nonce_for(&page.body, a);
    assert_eq!(
        respond(&path, &tokens, LOCAL, &post(&format!("id={a}&n={n}"))).status,
        200
    );
    (path, tokens, a)
}

fn page_of(path: &Path, tokens: &Tokens) -> String {
    respond(path, tokens, LOCAL, &get(&tokens.issue())).body
}

#[test]
fn corrected_row_replaces_the_old_one() {
    let (path, tokens, a) = confirmed_row("correct", "works Monday to Friday");
    let conn = Connection::open(&path).unwrap();
    let page = page_of(&path, &tokens);
    assert!(
        page.contains("works Monday to Friday"),
        "confirmed rows are listed"
    );
    let n = nonce_in(&page, "correct", a);
    let later: Timestamp = "2026-06-01T00:00:00Z".parse().unwrap();
    let req = post_to(
        "/correct",
        &format!("id={a}&n={n}&body=works+Tuesday+%E3%81%8B%E3%82%89"),
    );
    let done = about_you::respond(&path, &tokens, LOCAL, &req, later, &TimeZone::UTC);
    assert_eq!(done.status, 200);

    let rows = rows(&path);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1, "replaced");
    assert_eq!(rows[1].1, "confirmed");
    assert_eq!(
        rows[1].2.as_deref(),
        Some("2026-06-01T00:00:00Z"),
        "its date"
    );
    assert_eq!(rows[1].3, "person");
    let replaces: i64 = conn
        .query_row(
            "SELECT replaces FROM about_you WHERE id = ?1",
            [rows[1].0],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(replaces, a);

    let section = about_you::prompt_section(&conn).unwrap();
    assert!(section.contains("works Tuesday から"));
    assert!(
        !section.contains("Monday"),
        "the old row no longer reaches a prompt"
    );
    assert!(!done.body.contains("Monday"));
    assert_eq!(respond(&path, &tokens, LOCAL, &req).status, 403, "used");
}

#[test]
fn a_correction_needs_a_confirmed_row_a_body_and_its_own_nonce() {
    let (path, tokens, a) = confirmed_row("correct-refused", "x");
    let conn = Connection::open(&path).unwrap();
    let p = about_you::propose(&conn, "still only proposed", now()).unwrap();
    let page = page_of(&path, &tokens);
    let (na, np) = (nonce_in(&page, "correct", a), nonce_for(&page, p));
    let correct = |id: i64, n: &str, body: &str, peer: bool| {
        let req = post_to("/correct", &format!("id={id}&n={n}&body={body}"));
        respond(&path, &tokens, peer, &req).status
    };
    // A proposal's confirm nonce is not a correction; a blank body changes nothing.
    assert_eq!(correct(p, &np, "y", LOCAL), 403);
    assert_eq!(correct(a, &na, "+", LOCAL), 400);
    assert_eq!(correct(a, &na, "y", REMOTE), 403);
    let rows = rows(&path);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1, "confirmed");
    assert_eq!(rows[1].1, "proposed");
}

#[test]
fn deleted_row_no_longer_reaches_a_prompt() {
    let (path, tokens, a) = confirmed_row("delete", "keeps a diary");
    let conn = Connection::open(&path).unwrap();
    // Correct once, so the row has an older version; delete takes that too.
    let n = nonce_in(&page_of(&path, &tokens), "correct", a);
    let c = post_to("/correct", &format!("id={a}&n={n}&body=keeps+a+blog"));
    assert_eq!(respond(&path, &tokens, LOCAL, &c).status, 200);
    let new_id = rows(&path)[1].0;
    assert!(
        about_you::prompt_section(&conn)
            .unwrap()
            .contains("keeps a blog")
    );

    let page = page_of(&path, &tokens);
    let n = nonce_in(&page, "delete", new_id);
    // The correct form's nonce is not a delete nonce.
    let wrong = nonce_in(&page, "correct", new_id);
    let swapped = post_to("/delete", &format!("id={new_id}&n={wrong}"));
    assert_eq!(respond(&path, &tokens, LOCAL, &swapped).status, 403);
    let req = post_to("/delete", &format!("id={new_id}&n={n}"));
    assert_eq!(respond(&path, &tokens, REMOTE, &req).status, 403);
    assert!(about_you::prompt_section(&conn).unwrap().contains("blog"));
    assert_eq!(respond(&path, &tokens, LOCAL, &req).status, 200);
    assert_eq!(about_you::prompt_section(&conn).unwrap(), "");
    assert!(
        rows(&path).is_empty(),
        "the row and its older version are gone"
    );
    assert_eq!(respond(&path, &tokens, LOCAL, &req).status, 403, "used");
}

/// kureha#181: the delete of a row already handed to a model provider says it cannot be taken
/// back; a row never handed says nothing of the kind.
#[test]
fn deleting_a_row_given_to_a_provider_says_it_cannot_be_taken_back() {
    for handed in [true, false] {
        let (path, tokens, a) = confirmed_row(if handed { "del-handed" } else { "del-not" }, "x");
        let conn = Connection::open(&path).unwrap();
        if handed {
            for at in ["2026-05-02T03:30:00Z", "2026-05-03T03:30:00Z"] {
                conn.execute(
                    "INSERT INTO handover (account, at, provider, model, source_table, source_id)
                     VALUES (1, ?1, 'provider-a', 'model-x', 'about_you', ?2)",
                    rusqlite::params![at, a],
                )
                .unwrap();
            }
            // Not this row: another table with the same id.
            conn.execute(
                "INSERT INTO handover (account, at, provider, model, source_table, source_id)
                 VALUES (1, '2026-05-03T03:30:00Z', 'provider-z', NULL, 'utterance', ?1)",
                [a],
            )
            .unwrap();
        }
        let n = nonce_in(&page_of(&path, &tokens), "delete", a);
        let req = post_to("/delete", &format!("id={a}&n={n}"));
        let done = respond(&path, &tokens, LOCAL, &req);
        assert_eq!(done.status, 200);
        assert!(done.body.contains("削除しました"), "{}", done.body);
        assert_eq!(
            done.body.contains("取り戻せません"),
            handed,
            "{}",
            done.body
        );
        if handed {
            for want in [
                "provider-a",
                "model-x",
                "2026-05-02T03:30:00Z",
                "2026-05-03T03:30:00Z",
            ] {
                assert!(done.body.contains(want), "{want}: {}", done.body);
            }
            assert!(!done.body.contains("provider-z"), "{}", done.body);
        }
    }
}

/// A stand-in for Discord that keeps what the bot sent to the person.
struct StandIn {
    sent: std::sync::Mutex<Vec<String>>,
}

impl kureha::bot::Discord for StandIn {
    async fn send(&self, _: u64, msg: kureha::bot::Outgoing) -> Result<(), String> {
        self.sent.lock().unwrap().push(msg.text);
        Ok(())
    }
    async fn open_dm(&self, user: u64) -> Result<u64, String> {
        Ok(1000 + user)
    }
    async fn respond(
        &self,
        _: &kureha::bot::InteractionRef,
        _: kureha::bot::Outgoing,
    ) -> Result<(), String> {
        Ok(())
    }
    async fn defer(&self, _: &kureha::bot::InteractionRef) -> Result<(), String> {
        Ok(())
    }
    async fn followup(
        &self,
        _: &kureha::bot::InteractionRef,
        _: kureha::bot::Outgoing,
    ) -> Result<(), String> {
        Ok(())
    }
}

struct NoModel;

impl kureha::bot::Model for NoModel {
    async fn ask(
        &self,
        _: &std::sync::Arc<kureha::bot::Children>,
        _: String,
    ) -> Result<String, kureha::bot::ModelError> {
        Ok("[]".to_string())
    }
}

struct Quiet;

impl kureha::bot::Log for Quiet {
    fn line(&self, _: &str) {}
}

const LINK_HEAD: &str = "「あなたについて」の確認ページです";

/// The `host:port` and the token of an about-you link.
fn parts(link: &str) -> (String, String) {
    let rest = &link[link.find("http://").unwrap() + "http://".len()..];
    let (addr, token) = rest.split_once("/?t=").unwrap();
    (addr.to_string(), token.trim().to_string())
}

/// Sends `word` to a bot that runs the about-you page over `path`; with `start` the start link
/// is waited for first. Returns everything the bot sent to the person.
async fn say_page_word(path: &Path, word: &str, start: bool) -> Vec<String> {
    use kureha::bot::{Bot, Config, Incoming};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    let discord = Arc::new(StandIn {
        sent: Default::default(),
    });
    let config = Config {
        person: 1,
        defer_after: Duration::from_secs(30),
        stop_limit: Duration::from_secs(5),
    };
    let bot = Bot::new(config, discord.clone(), NoModel, Arc::new(Quiet));
    tokio::spawn(about_you::run(bot.clone(), path.to_path_buf()));
    let wait = |n: usize| {
        let d = discord.clone();
        async move {
            let began = Instant::now();
            while d.sent.lock().unwrap().len() < n {
                assert!(began.elapsed() < Duration::from_secs(10), "timed out");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    };
    let before = usize::from(start);
    wait(before).await;
    bot.handle(Incoming::Message {
        channel: 1001,
        guild: None,
        author: 1,
        text: word.into(),
    })
    .await
    .unwrap();
    // The read-only page does not run here: the word has a text of its own.
    wait(before + 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    discord.sent.lock().unwrap().clone()
}

/// One GET to `addr` with the given Host; the status.
async fn get_status(addr: &str, token: &str, host: &str) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!("GET /?t={token} HTTP/1.1\r\nHost: {host}\r\n\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[test]
fn the_page_word_sends_an_about_you_link_when_a_row_is_held() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    for (n, word) in ["screen", "SCREEN", "画面"].into_iter().enumerate() {
        // A proposed row, then a confirmed one: each is held.
        for (kind, path) in [
            ("proposed", {
                let path = db(&format!("word-proposed-{n}"));
                let conn = Connection::open(&path).unwrap();
                about_you::propose(&conn, "Works Tuesday to Saturday", now()).unwrap();
                path
            }),
            (
                "confirmed",
                confirmed_row(&format!("word-confirmed-{n}"), "Works Tuesday").0,
            ),
        ] {
            let all = rt.block_on(say_page_word(&path, word, true));
            let links: Vec<&String> = all.iter().filter(|t| t.contains(LINK_HEAD)).collect();
            assert_eq!(
                links.len(),
                2,
                "{word} {kind}: the start link and the word's: {all:?}"
            );
            let (start_addr, start_token) = parts(links[0]);
            let (addr, token) = parts(links[1]);
            assert_eq!(start_addr, addr);
            assert_ne!(start_token, token, "a fresh link");
            // The same checks as today: a foreign Host is refused, the link opens once.
            assert_eq!(
                rt.block_on(get_status(&addr, &start_token, "evil.example")),
                403
            );
            assert_eq!(
                rt.block_on(get_status(&addr, &token, &addr)),
                200,
                "{word} {kind}"
            );
            assert_eq!(rt.block_on(get_status(&addr, &token, &addr)), 403, "once");
        }

        // No row held: no about-you link, only the word's own text.
        let path = db(&format!("word-none-{n}"));
        let all = rt.block_on(say_page_word(&path, word, false));
        assert_eq!(all.len(), 1, "{word}: {all:?}");
        assert!(!all[0].contains(LINK_HEAD), "{all:?}");
    }
}
