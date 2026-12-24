//! kureha#291: a button of the approval page takes the characters that are approved nowhere
//! (kureha#281) out of the text in the field, and approves nothing. All mail here is made up.

use jiff::Timestamp;
use kureha::bot::approval::{self, Tokens};
use kureha::bot::page::Response;
use kureha::store;
use rusqlite::types::Value;
use rusqlite::{Connection, params};
use serde_json::json;
use std::path::PathBuf;

const HOST: &str = "127.0.0.1:4000";
const LABEL: &str = "承認できない文字を取り除く";
const NOTHING_APPROVED: &str = "この操作では、何も承認していません。";
const IS_APPROVED: &str = "承認済みです";
const NOT_YET: &str = "まだ承認していません";
const DRAFT_HEADING: &str = "<p>元の下書き:</p>";

/// Characters of both kinds; a whole joined emoji is no hidden character.
const BOTH: &str = "می\u{200c}خواهم 葛\u{e0100}城 様\n\n火曜の\u{202e}10時に\u{200b}伺い\u{7}ます\
                    \u{e0041}。\u{200b}👨\u{200d}👩\u{200d}👧";
/// [`BOTH`] without the kind that is approved nowhere.
const LEFT: &str =
    "می\u{200c}خواهم 葛\u{e0100}城 様\n\n火曜の10時に伺います。👨\u{200d}👩\u{200d}👧";
const LEFT_MARKED: &str =
    "میU+200Cخواهم 葛U+E0100城 様\n\n火曜の10時に伺います。👨\u{200d}👩\u{200d}👧";

type Fields = Vec<(String, String)>;

fn now() -> Timestamp {
    "2026-12-20T09:00:00Z".parse().unwrap()
}

struct Record {
    path: PathBuf,
    tokens: Tokens,
}

impl Record {
    fn empty(name: &str) -> Record {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("take-out-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kureha.db");
        store::open(&path).unwrap();
        let tokens = Tokens::new();
        Record { path, tokens }
    }

    /// A record with one draft `body`.
    fn new(name: &str, body: &str) -> Record {
        let record = Record::empty(name);
        record.draft("春", body);
        record
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.path).unwrap()
    }

    /// Adds a mail of `subject`, its open matter and a draft `body`.
    fn draft(&self, subject: &str, body: &str) {
        let c = self.conn();
        let n: i64 = c
            .query_row("SELECT count(*) FROM matter", [], |r| r.get(0))
            .unwrap();
        self.mail(&format!("<m{n}@example.com>"), "v1", subject);
        c.execute(
            "INSERT INTO matter (account, kind, summary, state, written_by, created_at,
                                 source_observation_id)
             SELECT 1, 'needs_reply', 'reply to ann', 'open', 'ai', ?1, max(id)
             FROM source_observation",
            [now().to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO draft (account, matter_id, body, recipients, source_version, written_at)
             VALUES (1, ?1, ?2, '[\"ann@example.com\"]', 'v1', ?3)",
            params![c.last_insert_rowid(), body, now().to_string()],
        )
        .unwrap();
    }

    fn mail(&self, source_ref: &str, version: &str, subject: &str) {
        let detail = json!({
            "thread": source_ref, "from": "ann@example.com", "subject": subject,
            "date": "2026-12-20T09:00:00Z"
        });
        self.conn()
            .execute(
                "INSERT INTO source_observation
                     (account, source, source_ref, version, body, detail, observed_at)
                 VALUES (1, 'mail', ?1, ?2, 'Can we meet?', ?3, ?4)",
                params![source_ref, version, detail.to_string(), now().to_string()],
            )
            .unwrap();
    }

    /// The approved bodies, and whether each was revoked.
    fn approvals(&self) -> Vec<(String, bool)> {
        let c = self.conn();
        let mut s = c
            .prepare("SELECT body, revoked_at IS NOT NULL FROM approval ORDER BY id")
            .unwrap();
        let rows = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// Every row of the tables that an approval writes.
    fn written(&self) -> Vec<Vec<Value>> {
        let c = self.conn();
        let mut all = Vec::new();
        for table in ["approval", "approval_shown", "event", "track_record"] {
            let mut s = c.prepare(&format!("SELECT * FROM {table}")).unwrap();
            let n = s.column_count();
            let rows = s
                .query_map([], |r| (0..n).map(|i| r.get(i)).collect())
                .unwrap();
            all.extend(rows.map(Result::unwrap));
        }
        all
    }

    fn page(&self) -> String {
        let token = self.tokens.issue();
        let request = format!("GET /?t={token} HTTP/1.1\r\nHost: {HOST}\r\n\r\n");
        let r = approval::respond(&self.path, &self.tokens, true, &request, now());
        assert_eq!(r.status, 200, "{}", r.body);
        r.body
    }

    fn post(&self, form: &str) -> Response {
        let request = format!(
            "POST /approve HTTP/1.1\r\nHost: {HOST}\r\nOrigin: http://{HOST}\r\n\
             Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}",
            form.len()
        );
        approval::respond(&self.path, &self.tokens, true, &request, now())
    }

    /// Presses the button of `page`'s first edit form with `body` in the field.
    fn take_out(&self, page: &str, body: &str) -> Response {
        self.post(&encoded(&pressed(page, body)))
    }

    /// Presses 「この内容で承認」 of `page`'s first edit form with `body` in the field.
    fn approve(&self, page: &str, body: &str) -> Response {
        self.post(&encoded(&edited(page, body)))
    }
}

/// As a browser submits a form, the line breaks of a value as CRLF.
fn encoded(fields: &Fields) -> String {
    let value = |v: &str| -> String {
        let bytes = v.replace('\n', "\r\n").into_bytes();
        bytes.iter().map(|b| format!("%{b:02X}")).collect()
    };
    let pairs = fields.iter().map(|(k, v)| match k.as_str() {
        // The button's own value needs no escape, and a browser writes none.
        "take_out" => format!("{k}={v}"),
        _ => format!("{k}={}", value(v)),
    });
    pairs.collect::<Vec<_>>().join("&")
}

/// The page's first edit form.
fn edit_form(page: &str) -> &str {
    let form = page.split_once("data-kind=\"edit\"").expect("an edit form");
    form.1.split_once("</form>").unwrap().0
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let tag = tag.split_once('>').map_or(tag, |(tag, _)| tag);
    let value = tag.split_once(&format!(" {name}=\""))?.1;
    Some(value.split('"').next().unwrap().to_string())
}

/// The fields the edit form posts with `body` in it.
fn edited(page: &str, body: &str) -> Fields {
    let inputs = edit_form(page).split("<input").skip(1);
    let mut fields: Fields = inputs
        .map(|i| {
            (
                attribute(i, "name").unwrap(),
                attribute(i, "value").unwrap(),
            )
        })
        .collect();
    fields.push(("body".into(), body.into()));
    fields
}

/// The name and the value of the button that takes characters out, when the page has one.
fn button(page: &str) -> Option<(String, String)> {
    let tag = page.split("<button").skip(1).find(|b| b.contains(LABEL))?;
    let form = edit_form(page);
    assert!(form.contains(LABEL), "it posts the field: {form}");
    Some((attribute(tag, "name")?, attribute(tag, "value")?))
}

fn pressed(page: &str, body: &str) -> Fields {
    let mut fields = edited(page, body);
    fields.push(button(page).expect("the button"));
    fields
}

/// What the first text field of the page holds, as a browser has it, and its tag's attributes.
fn field(page: &str) -> (String, &str) {
    let area = page.split_once("<textarea").expect("a text field").1;
    let (tag, area) = area.split_once('>').unwrap();
    let area = area.split_once("</textarea>").unwrap().0;
    let area = area.strip_prefix('\n').unwrap_or(area);
    let text = area.replace("&lt;", "<").replace("&gt;", ">");
    (text.replace("&quot;", "\"").replace("&amp;", "&"), tag)
}

/// What is read on the page outside the text fields.
fn read(page: &str) -> String {
    let mut out = String::new();
    for (i, part) in page.split("<textarea").enumerate() {
        let part = match i {
            0 => part,
            _ => part.split_once("</textarea>").unwrap().1,
        };
        for piece in part.split('<') {
            out.push_str(piece.split_once('>').map_or(piece, |(_, text)| text));
        }
    }
    out
}

/// The first line of the page's answer to a form.
fn lead(page: &str) -> String {
    let body = page.split_once("</h1>").unwrap().1;
    read(body.split_once("</p>").unwrap().0)
}

#[test]
fn the_press_takes_out_the_one_kind_and_keeps_the_other() {
    let record = Record::new("both", BOTH);
    let page = record.page();
    let before = record.written();
    let r = record.take_out(&page, &field(&page).0);
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(field(&r.body).0, LEFT);
    let said = lead(&r.body);
    let told = "承認できない文字を5個取り除きました（U+202E、U+200B、U+0007、U+E0041）。";
    assert!(said.contains(told), "{said}");
    assert!(said.contains(NOTHING_APPROVED), "{said}");
    // What may stay is marked, and the draft below still shows where the others stood.
    let seen = read(&r.body);
    assert!(seen.contains(LEFT_MARKED), "{seen}");
    assert!(seen.contains("火曜のU+202E10時に"), "{seen}");
    // Nothing is approved or written by it.
    assert_eq!(record.written(), before);
    assert_eq!(record.approvals(), []);
}

#[test]
fn the_draft_has_a_heading_after_the_press_alone() {
    let record = Record::new("heading", BOTH);
    let page = record.page();
    assert!(!page.contains(DRAFT_HEADING), "{page}");
    let r = record.take_out(&page, BOTH);
    let (above, draft) = r.body.split_once(DRAFT_HEADING).expect("the heading");
    // The text that is left stands above it, and the draft with its marks directly below.
    assert!(read(above).contains(LEFT_MARKED), "{above}");
    assert!(above.contains("<textarea"), "{above}");
    assert!(draft.starts_with("<p style="), "{draft}");
    assert!(read(draft).starts_with("میU+200C"), "{draft}");
    assert!(!draft.contains(DRAFT_HEADING), "{draft}");
    // An edit that was refused is drawn as before.
    let refused = record.approve(&r.body, &format!("{LEFT}\u{202e}"));
    assert_eq!(refused.status, 409, "{}", refused.body);
    assert!(!refused.body.contains(DRAFT_HEADING), "{}", refused.body);
}

#[test]
fn it_starts_from_what_the_person_has_in_the_field() {
    let record = Record::new("edited", BOTH);
    let page = record.page();
    let r = record.take_out(&page, "水曜に\u{2067}変えます <&>。\n葛\u{e0100}城");
    assert_eq!(field(&r.body).0, "水曜に変えます <&>。\n葛\u{e0100}城");
    assert!(lead(&r.body).contains("1個取り除きました（U+2067）"));

    // Taken out by hand before the press.
    let page = record.page();
    let r = record.take_out(&page, "水曜に。");
    assert_eq!(field(&r.body).0, "水曜に。");
    let said = lead(&r.body);
    assert!(said.contains("取り除く文字はありませんでした"), "{said}");
    assert!(said.contains(NOTHING_APPROVED), "{said}");
}

#[test]
fn what_is_left_is_approved_by_the_button_that_is_there_for_it() {
    let record = Record::new("approved", BOTH);
    let page = record.page();
    let r = record.take_out(&page, BOTH);
    assert!(!r.body.contains("data-kind=\"as-is\""), "{}", r.body);
    // A character put back is refused as in any edited body.
    let again = record.approve(&r.body, &format!("{LEFT}\u{202e}"));
    assert_eq!(again.status, 409, "{}", again.body);
    assert_eq!(record.approvals(), []);
    // The refused edit has the button again; what it leaves is approved as it was shown.
    let r = record.take_out(&again.body, &field(&again.body).0);
    let r = record.approve(&r.body, &field(&r.body).0);
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(record.approvals(), [(LEFT.to_string(), false)]);
}

#[test]
fn an_approval_that_holds_stays() {
    let record = Record::new("holds", BOTH);
    let page = record.page();
    let r = record.take_out(&page, BOTH);
    let r = record.approve(&r.body, LEFT);
    assert_eq!(r.status, 200, "{}", r.body);
    let refused = record.approve(&r.body, &format!("{LEFT}\u{202e}"));
    assert_eq!(refused.status, 409, "{}", refused.body);
    let before = record.written();
    // What is left is the approved text again: the page calls it so.
    let r = record.take_out(&refused.body, &field(&refused.body).0);
    assert_eq!(field(&r.body).0, LEFT);
    assert_eq!(record.written(), before);
    assert_eq!(record.approvals(), [(LEFT.to_string(), false)]);
    let seen = read(&r.body);
    assert!(seen.contains(IS_APPROVED), "{seen}");
    assert!(seen.contains("承認済みの本文:"), "{seen}");
    assert!(!seen.contains(NOT_YET), "{seen}");
}

#[test]
fn the_button_is_there_only_while_the_field_holds_such_a_character() {
    let record = Record::new("there", BOTH);
    let page = record.page();
    assert!(button(&page).is_some(), "{page}");
    let why = "を押すと、欄の本文からまとめて取り除けます（押しても、承認はされません）";
    assert!(read(&page).contains(why), "{page}");
    let after = record.take_out(&page, BOTH).body;
    assert!(!after.contains(LABEL), "{after}");
    let gone = "上の欄の本文には、もうありません。";
    assert!(read(&after).contains(gone), "{after}");

    for (i, body) in ["伺います。", LEFT].into_iter().enumerate() {
        let page = Record::new(&format!("none-{i}"), body).page();
        assert!(!page.contains(LABEL), "{page}");
        assert!(!page.contains(gone), "{page}");
    }
    // A text field holds a lone carriage return as a line break.
    let page = Record::new("lone-cr", "一行目\r二行目").page();
    assert!(!page.contains(LABEL), "{page}");
    assert!(read(&page).contains(gone), "{page}");
    // The page cannot change the subject, so it offers no approval.
    let record = Record::empty("subject");
    record.draft("春\u{202e}の旅", BOTH);
    let page = record.page();
    assert!(!page.contains(LABEL) && !page.contains("<form"), "{page}");

    // A clean draft, and an edit that was refused.
    let record = Record::new("refused", "伺います。");
    let refused = record.approve(&record.page(), "伺い\u{202e}ます！").body;
    let r = record.take_out(&refused, &field(&refused).0);
    assert_eq!(field(&r.body).0, "伺います！");
    assert_eq!(record.approvals(), []);
}

#[test]
fn a_nonce_presses_once_and_for_its_own_draft() {
    let record = Record::new("nonce", BOTH);
    record.draft("夏", "別の\u{202e}下書き");
    let page = record.page();
    let press = pressed(&page, BOTH);
    let r = record.post(&encoded(&press));
    assert_eq!((r.status, field(&r.body).0.as_str()), (200, LEFT));
    assert_eq!(record.post(&encoded(&press)).status, 403);

    let second = page.split_once("</section>").unwrap().1;
    let mut other = pressed(second, BOTH);
    let id = press.iter().find(|(k, _)| k == "id").unwrap().clone();
    *other.iter_mut().find(|(k, _)| k == "id").unwrap() = id;
    assert_eq!(record.post(&encoded(&other)).status, 403);
    assert_eq!(record.approvals(), []);
}

#[test]
fn a_press_in_any_other_shape_approves_nothing() {
    let record = Record::new("shape", "伺います。");
    for shape in [
        "take_out=%ZZ",
        "take_out=0",
        "take_out=",
        "take_out",
        "take%5Fout=2",
        "take_out=1&take_out=1",
    ] {
        let form = encoded(&edited(&record.page(), "伺います！"));
        let r = record.post(&format!("{form}&{shape}"));
        assert_eq!(r.status, 400, "{shape}: {}", r.body);
        assert_eq!(record.approvals(), [], "{shape}");
    }
    // With no text to take them out of.
    let mut form = edited(&record.page(), "");
    form.retain(|(k, _)| k != "body");
    let r = record.post(&format!("{}&take_out=1", encoded(&form)));
    assert_eq!(r.status, 400, "{}", r.body);
}

/// Requires that `page` shows [`LEFT`] with its marks, and as it is in a field that posts nothing.
fn to_copy(page: &str) {
    assert!(!page.contains("<form"), "{page}");
    assert!(read(page).contains(LEFT_MARKED), "{page}");
    let (text, tag) = field(page);
    assert_eq!(text, LEFT);
    assert!(tag.contains(" readonly") && !tag.contains("name="), "{tag}");
}

#[test]
fn the_text_is_there_to_copy_where_the_draft_can_no_longer_be_approved() {
    let dismissed = Record::new("dismissed", BOTH);
    let page = dismissed.page();
    let c = dismissed.conn();
    c.execute("UPDATE matter SET state = 'dropped'", [])
        .unwrap();
    let r = dismissed.take_out(&page, BOTH);
    to_copy(&r.body);
    let seen = read(&r.body);
    let gone = "この下書きは、もう承認待ちではありません。";
    assert!(seen.contains(gone), "{seen}");
    assert_eq!(dismissed.approvals(), []);

    let newer = Record::new("newer", BOTH);
    let page = newer.page();
    newer.mail("<m0@example.com>", "v2", "春");
    let r = newer.take_out(&page, BOTH);
    to_copy(&r.body);
    let (_, draft) = r.body.split_once(DRAFT_HEADING).expect("the heading");
    assert!(read(draft).contains("火曜のU+202E10時に"), "{draft}");
    assert_eq!(newer.approvals(), []);
}

#[test]
fn the_text_is_there_to_copy_when_the_record_cannot_be_read() {
    let record = Record::new("unreadable", BOTH);
    let press = encoded(&pressed(&record.page(), BOTH));
    std::fs::remove_file(&record.path).unwrap();
    let r = record.post(&press);
    assert_eq!(r.status, 500, "{}", r.body);
    assert!(read(&r.body).contains("記録を読めませんでした。"));
    to_copy(&r.body);
}

#[test]
fn a_nul_is_never_in_the_field() {
    // The HTML parser would make a U+FFFD of it there.
    let record = Record::new("nul", "一\r\0\n二\0");
    let page = record.page();
    assert!(!page.contains('\0'), "{page:?}");
    assert_eq!(field(&page).0, "一\n\n二");
    assert!(!page.contains(LABEL), "{page}");
    assert!(read(&page).contains("二U+0000"), "{page}");
    let r = record.approve(&page, &field(&page).0);
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(record.approvals(), [("一\n\n二".to_string(), false)]);

    let record = Record::new("nul-both", "一\0二\u{202e}三");
    let page = record.page();
    let r = record.take_out(&page, &field(&page).0);
    assert_eq!(field(&r.body).0, "一二三");
    assert!(!r.body.contains('\0'), "{:?}", r.body);
}
