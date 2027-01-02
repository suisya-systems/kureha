//! The life of the record (kureha#460): a button from before an older record was put back does
//! nothing.
//!
//! A record that is put back gives the numbers used since out again, and has forgotten what was
//! pressed since, while the old buttons stay in Discord. So the record has a life, a random name that
//! changes when an older record is put back. Every button but stop carries it ([`Lived`], the way out
//! below `Bounded`), and [`Life::admit`] refuses every other one before any module sees the press.
//!
//! **How a record that was put back is seen.** Beside the record stands a mark, `<record>.mark`. To
//! mark ([`mark`]) is two writes: an event [`MARKED`] with a fresh random name, then the mark with that
//! name and what tells the record's file from another. The event log only grows, so a record that goes
//! on holds that event as its newest of the kind, and an older one does not. The bot marks at each
//! start and in each daily copy, before the copy has its name; nothing else marks. A kill between the
//! two writes makes the next start take the record as put back, which errs on the safe side.
//!
//! **What it does not see:** a copy made while kureha ran, written over the record in place; a folder
//! put back together with its mark, unless the file differs; and a kureha without this module that was
//! used on the record in between, whose buttons carry nothing. The person deletes the mark first
//! (`docs/release.md`, section 5): a record with no mark always counts as put back.

use super::text::Text;
use super::{
    Button, Discord, Form, Incoming, InteractionRef, Laid, LaidError, Outgoing, Past, STOP_ID,
    WordsForm, approval,
};
use crate::{Error, service, store};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::Value;
use std::future::Future;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The event a mark names; its ref is the random name.
pub const MARKED: &str = "record_marked";
/// The event of a start that found an older record, or none it could tell; its ref is the name of the
/// life that begins, its detail `before=<the highest message id the record knew>`.
pub const PUT_BACK: &str = "record_put_back";

/// The hex digits of a life's name.
const NAME: usize = 20;
/// Between a button's own id and the life.
const SIGN: char = '~';
/// What every button's id grows by on its way out.
pub(super) const ADDED: usize = NAME + 1;
/// In the place of a life, on a message from before that is drawn again. It is no life.
const BEFORE: &str = "before";

/// The record's life, as a start read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Life {
    name: String,
    /// The highest message id from before this life. Discord's ids grow with time.
    before: u64,
}

/// A button's own id, without the life it may carry.
pub(super) fn own_id(custom_id: &str) -> &str {
    custom_id
        .rsplit_once(SIGN)
        .map_or(custom_id, |(own, _)| own)
}

impl Life {
    /// `ev` as the modules know it, or the press to refuse: one of a button that does not carry this
    /// life. Stop names no record and always goes through, and a form's ticket is in memory.
    pub(super) fn admit(&self, mut ev: Incoming) -> Result<Incoming, InteractionRef> {
        if let Incoming::Button {
            custom_id,
            interaction,
            ..
        } = &mut ev
            && custom_id != STOP_ID
        {
            match custom_id.rsplit_once(SIGN) {
                Some((own, life)) if life == self.name => *custom_id = own.to_string(),
                _ => return Err(interaction.clone()),
            }
        }
        Ok(ev)
    }

    /// What the buttons of message `id` carry; `None`: a message that is new.
    fn sign(&self, id: Option<u64>) -> &str {
        match id {
            Some(id) if id <= self.before => BEFORE,
            _ => &self.name,
        }
    }
}

/// The words of a refused press.
pub(super) fn refused() -> Outgoing {
    Outgoing::fixed(Text::OldButton)
}

// ---- the mark

/// `<record>.mark`, by the one path of the record, and that path.
fn paths(db: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let record = service::resolved(db)?;
    let mut mark = record.clone().into_os_string();
    mark.push(".mark");
    Ok((record, mark.into()))
}

/// What a mark says of the event `name` and the file `record`: the inode, and the time the file was
/// made where the file system tells it. The device is left out: its number can change at a reboot.
fn words(record: &Path, name: &str) -> io::Result<String> {
    let file = std::fs::metadata(record)?;
    let made = file
        .created()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or("-".to_string(), |t| t.as_nanos().to_string());
    Ok(format!("{HEAD}{name} {} {made}\n", file.ino()))
}

/// What a mark begins with, and more bytes than one has.
const HEAD: &str = "kureha-mark ";
const MOST: u64 = 200;

/// What stands at `path`, a mark's place; `None`: nothing. An error when it is no mark, be it whole or cut
/// off by a kill: a link (it may be the very name the record is opened by), a pipe, another file.
fn read_mark(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let there = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        there => there?,
    };
    if there.is_file() && there.len() <= MOST {
        let found = std::fs::read(path)?;
        if found.starts_with(HEAD.as_bytes()) || HEAD.as_bytes().starts_with(&found) {
            return Ok(Some(found));
        }
    }
    Err(io::Error::other(format!(
        "{} は kureha のしるしではありません。別の場所へ動かしてください",
        path.display()
    )))
}

/// Marks the record at `db`, whose connection `conn` is: the event, then the file, each synced.
pub(crate) fn mark(conn: &Connection, db: &Path, now: Timestamp) -> Result<(), Error> {
    let name = approval::random_hex();
    store::append(conn, now, MARKED, &name, "")?;
    write_mark(db, &name).map_err(|e| unusable(db, &e))
}

fn write_mark(db: &Path, name: &str) -> io::Result<()> {
    let (record, mark) = paths(db)?;
    let mut tmp = mark.clone().into_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // Nothing of anyone else is replaced or removed.
    read_mark(&mark)?;
    read_mark(&tmp)?;
    // Only the bot that holds the record marks, one at a time: a file there was left by a kill.
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let written = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(words(&record, name)?.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, &mark)?;
        std::fs::File::open(mark.parent().unwrap_or(Path::new("/")))?.sync_all()
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// In the person's language: it ends a start. It names the mark where it stands, also when `db` is a link.
fn unusable(db: &Path, e: &io::Error) -> Error {
    let mark = paths(db).map_or_else(|_| db.to_path_buf(), |(_, mark)| mark);
    Error::Io(io::Error::other(format!(
        "記録のしるし（{}）を読み書きできません：{e}",
        mark.display()
    )))
}

fn newest(conn: &Connection, kind: &str) -> Result<Option<(String, String)>, Error> {
    let found = conn.query_row(
        "SELECT \"ref\", detail FROM event WHERE kind = ?1 ORDER BY id DESC LIMIT 1",
        [kind],
        |r| Ok((r.get(0)?, r.get(1)?)),
    );
    Ok(found.optional()?)
}

/// The life the record is in; `None` when it has none that reads.
fn current(conn: &Connection) -> Result<Option<Life>, Error> {
    Ok(newest(conn, PUT_BACK)?.and_then(|(name, detail)| {
        let before = detail.strip_prefix("before=")?.parse().ok()?;
        Some(Life { name, before })
    }))
}

/// Whether the record at `db` was ever marked: a mark stands beside it, whole or cut off, also when it is
/// of another record that stood there, or the record holds the event of one.
pub(super) fn ever_marked(conn: &Connection, db: &Path) -> Result<bool, Error> {
    let beside = paths(db).and_then(|(_, mark)| read_mark(&mark));
    let beside = beside.map_err(|e| unusable(db, &e))?;
    Ok(beside.is_some() || newest(conn, MARKED)?.is_some())
}

/// Whether the record is the one that was marked last, in the same file.
fn goes_on(conn: &Connection, db: &Path) -> Result<bool, Error> {
    let (record, mark) = paths(db).map_err(|e| unusable(db, &e))?;
    let Some(found) = read_mark(&mark).map_err(|e| unusable(db, &e))? else {
        return Ok(false);
    };
    let Some((name, _)) = newest(conn, MARKED)? else {
        return Ok(false);
    };
    let want = words(&record, &name).map_err(|e| unusable(db, &e))?;
    Ok(found.as_slice() == std::ffi::OsStr::new(&want).as_bytes())
}

/// The highest id of a message the record knows.
fn highest_message(conn: &Connection) -> Result<u64, Error> {
    let highest: Option<i64> = conn.query_row(
        "SELECT max(id) FROM (
             SELECT max(message_id) AS id FROM notice_message
             UNION ALL SELECT max(message_id) FROM request
             UNION ALL SELECT max(message_id) FROM job_card
             UNION ALL SELECT max(message_id) FROM decision)",
        [],
        |r| r.get(0),
    )?;
    Ok(highest.unwrap_or(0) as u64)
}

/// The look at a start, before the connection to Discord: the record's life, a new one when an older
/// record was put back or that cannot be told. `renew` is what else such a start writes, in the same
/// step. Then the record is marked. A mark that cannot be read or written ends the start.
pub(super) fn settle(
    conn: &Connection,
    db: &Path,
    now: Timestamp,
    renew: impl FnOnce(&Connection, Timestamp) -> Result<(), Error>,
) -> Result<Life, Error> {
    let life = match current(conn)? {
        Some(life) if goes_on(conn, db)? => life,
        _ => {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let life = Life {
                name: approval::random_hex()[..NAME].to_string(),
                before: highest_message(&tx)?,
            };
            renew(&tx, now)?;
            let detail = format!("before={}", life.before);
            store::append(&tx, now, PUT_BACK, &life.name, &detail)?;
            tx.commit()?;
            life
        }
    };
    mark(conn, db, now)?;
    Ok(life)
}

// ---- the way out

/// A [`Discord`] that puts the record's life on every button before the real one sees it. A bot that
/// was given no life adds nothing.
pub struct Lived<D> {
    inner: Arc<D>,
    life: Option<Life>,
}

/// Signs each button in the `components` of a layout.
fn sign_all(part: &mut Value, sign: &str) {
    match part {
        Value::Array(parts) => parts.iter_mut().for_each(|p| sign_all(p, sign)),
        Value::Object(fields) => {
            for (name, value) in fields {
                match value {
                    Value::String(id) if name == "custom_id" => sign_id(id, sign),
                    _ => sign_all(value, sign),
                }
            }
        }
        _ => {}
    }
}

fn sign_id(id: &mut String, sign: &str) {
    if id != STOP_ID {
        id.push(SIGN);
        id.push_str(sign);
    }
}

impl<D> Lived<D> {
    pub(super) fn new(inner: Arc<D>, life: Option<Life>) -> Self {
        Lived { inner, life }
    }

    pub(super) fn life(&self) -> Option<&Life> {
        self.life.as_ref()
    }

    fn plain(&self, id: Option<u64>, mut msg: Outgoing) -> Outgoing {
        if let Some(life) = &self.life {
            let sign = life.sign(id);
            let each = |b: &mut Button| sign_id(&mut b.custom_id, sign);
            msg.buttons.iter_mut().for_each(each);
        }
        msg
    }

    fn laid(&self, id: Option<u64>, mut msg: Laid) -> Laid {
        if let Some(life) = &self.life {
            sign_all(&mut msg.components, life.sign(id));
        }
        Laid {
            plain: self.plain(id, msg.plain),
            ..msg
        }
    }
}

// Every call of the trait is here, those with a default too: a default would go round the real one.
impl<D: Discord> Discord for Lived<D> {
    fn send(&self, channel: u64, msg: Outgoing) -> impl Future<Output = Result<(), String>> + Send {
        self.inner.send(channel, self.plain(None, msg))
    }
    fn open_dm(&self, user: u64) -> impl Future<Output = Result<u64, String>> + Send {
        self.inner.open_dm(user)
    }
    fn newest_messages(
        &self,
        channel: u64,
        before: Option<u64>,
    ) -> impl Future<Output = Result<Vec<Past>, String>> + Send {
        self.inner.newest_messages(channel, before)
    }
    fn send_note(
        &self,
        channel: u64,
        msg: Outgoing,
    ) -> impl Future<Output = Result<Option<u64>, String>> + Send {
        self.inner.send_note(channel, self.plain(None, msg))
    }
    fn edit(
        &self,
        channel: u64,
        id: u64,
        msg: Outgoing,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.inner.edit(channel, id, self.plain(Some(id), msg))
    }
    fn send_laid(
        &self,
        channel: u64,
        msg: Laid,
    ) -> impl Future<Output = Result<(), LaidError>> + Send {
        self.inner.send_laid(channel, self.laid(None, msg))
    }
    fn send_laid_note(
        &self,
        channel: u64,
        msg: Laid,
    ) -> impl Future<Output = Result<Option<u64>, LaidError>> + Send {
        self.inner.send_laid_note(channel, self.laid(None, msg))
    }
    fn edit_laid(
        &self,
        channel: u64,
        id: u64,
        msg: Laid,
    ) -> impl Future<Output = Result<(), LaidError>> + Send {
        self.inner.edit_laid(channel, id, self.laid(Some(id), msg))
    }
    fn respond(
        &self,
        interaction: &InteractionRef,
        msg: Outgoing,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.inner.respond(interaction, self.plain(None, msg))
    }
    fn defer(
        &self,
        interaction: &InteractionRef,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.inner.defer(interaction)
    }
    fn acknowledge(
        &self,
        interaction: &InteractionRef,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.inner.acknowledge(interaction)
    }
    fn ask_pin(
        &self,
        interaction: &InteractionRef,
        form: Form,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.inner.ask_pin(interaction, form)
    }
    fn ask_words(
        &self,
        interaction: &InteractionRef,
        form: WordsForm,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.inner.ask_words(interaction, form)
    }
    fn followup(
        &self,
        interaction: &InteractionRef,
        msg: Outgoing,
    ) -> impl Future<Output = Result<(), String>> + Send {
        self.inner.followup(interaction, self.plain(None, msg))
    }
    fn answer_deferred(
        &self,
        interaction: &InteractionRef,
        msg: Laid,
    ) -> impl Future<Output = Result<(), LaidError>> + Send {
        self.inner
            .answer_deferred(interaction, self.laid(None, msg))
    }
    fn followup_laid(
        &self,
        interaction: &InteractionRef,
        msg: Laid,
    ) -> impl Future<Output = Result<(), LaidError>> + Send {
        self.inner.followup_laid(interaction, self.laid(None, msg))
    }
}

/// `msg` as it goes to Discord in a run with a life: as a new message, or as an edit of message `id`.
#[cfg(test)]
pub(super) fn signed(id: Option<u64>, msg: Laid) -> Laid {
    let life = Life {
        name: "a".repeat(NAME),
        before: 100,
    };
    Lived::new(Arc::new(()), Some(life)).laid(id, msg)
}

#[cfg(test)]
mod tests {
    use super::super::{answer, layout};
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    const LIFE: &str = "0123456789abcdef0123";

    fn life() -> Life {
        Life {
            name: LIFE.to_string(),
            before: 100,
        }
    }

    // ---- the id

    /// Every form of a button's id but stop, at its widest: the numbers are SQLite's largest.
    fn widest() -> Vec<String> {
        let (n, hex) = (i64::MAX, "f".repeat(32));
        let halves = format!("{}.{}", &hex[..16], &hex[..16]);
        let mut all: Vec<String> = [
            "send",
            "send-cancel",
            "no-reply",
            "later:1h",
            "later:9am",
            "notice:useful",
            "notice:unneeded",
        ]
        .iter()
        .map(|own| format!("kureha:{own}:{n}"))
        .collect();
        all.extend(["send-anyway", "approve"].map(|own| format!("kureha:{own}:{n}:{n}")));
        let named = [
            "request:take",
            "request:no",
            "request:again",
            "decision:keep",
            "decision:drop",
            "decision:swap",
        ];
        all.extend(named.map(|own| format!("kureha:{own}:{n}:{halves}")));
        for own in [
            "lookup:take",
            "lookup:no",
            "lookup:cancel",
            "remind:no",
            "remind:cancel",
            "remind:take:9",
        ] {
            all.push(format!("kureha:{own}:{hex}"));
        }
        for yes in [true, false] {
            all.push(answer::button_id(yes, &hex));
            all.push(answer::pin_button_id(yes, &hex));
        }
        all.push(answer::explain_button_id(&hex));
        all.push(approval::PAGE_ID.to_string());
        all
    }

    #[test]
    fn every_id_with_a_life_fits_discord_and_keeps_its_colour() {
        for own in widest() {
            let mut id = own.clone();
            sign_id(&mut id, LIFE);
            assert_eq!(id.len(), own.len() + ADDED);
            assert!(id.len() <= 100, "{id}");
            assert_eq!(own_id(&id), own);
            assert_eq!(layout::button_style(&id), layout::button_style(&own));
        }
    }

    fn press(custom_id: &str) -> Incoming {
        Incoming::Button {
            author: 1,
            guild: None,
            channel: 2,
            interaction: at(),
            custom_id: custom_id.to_string(),
        }
    }

    fn at() -> InteractionRef {
        InteractionRef {
            id: 3,
            token: "t".to_string(),
        }
    }

    #[test]
    fn only_a_press_with_this_life_goes_on_and_without_it() {
        for own in widest() {
            let with = |life: &str| press(&format!("{own}~{life}"));
            assert_eq!(life().admit(with(LIFE)), Ok(press(&own)));
            let short = &LIFE[1..];
            for other in ["", BEFORE, short, "ffffffffffffffffffff"] {
                assert_eq!(life().admit(with(other)), Err(at()), "{own}~{other}");
            }
            assert_eq!(life().admit(press(&own)), Err(at()));
        }
        assert_eq!(life().admit(press(STOP_ID)), Ok(press(STOP_ID)));
        let said = Incoming::Message {
            author: 1,
            guild: None,
            channel: 2,
            text: "a~b".to_string(),
        };
        assert_eq!(life().admit(said.clone()), Ok(said));
    }

    // ---- the way out

    /// Notes each call, with the ids of its buttons.
    #[derive(Default)]
    struct Seen(Mutex<Vec<(&'static str, Vec<String>)>>);

    fn ids(part: &Value) -> Vec<String> {
        match part {
            Value::Array(parts) => parts.iter().flat_map(ids).collect(),
            Value::Object(fields) => {
                let own = fields.get("custom_id").and_then(Value::as_str);
                let inner = fields.values().flat_map(ids);
                own.map(str::to_string).into_iter().chain(inner).collect()
            }
            _ => Vec::new(),
        }
    }

    impl Seen {
        fn plain(&self, call: &'static str, msg: Outgoing) {
            let ids = msg.buttons.into_iter().map(|b| b.custom_id).collect();
            self.0.lock().unwrap().push((call, ids));
        }
        fn laid(&self, call: &'static str, msg: Laid) {
            let mut all = ids(&msg.components);
            all.extend(msg.plain.buttons.into_iter().map(|b| b.custom_id));
            self.0.lock().unwrap().push((call, all));
        }
    }

    impl Discord for Seen {
        async fn send(&self, _: u64, msg: Outgoing) -> Result<(), String> {
            self.plain("send", msg);
            Ok(())
        }
        async fn open_dm(&self, user: u64) -> Result<u64, String> {
            Ok(user + 1)
        }
        async fn send_note(&self, _: u64, msg: Outgoing) -> Result<Option<u64>, String> {
            self.plain("send_note", msg);
            Ok(Some(7))
        }
        async fn edit(&self, _: u64, _: u64, msg: Outgoing) -> Result<(), String> {
            self.plain("edit", msg);
            Ok(())
        }
        async fn send_laid(&self, _: u64, msg: Laid) -> Result<(), LaidError> {
            self.laid("send_laid", msg);
            Ok(())
        }
        async fn send_laid_note(&self, _: u64, msg: Laid) -> Result<Option<u64>, LaidError> {
            self.laid("send_laid_note", msg);
            Ok(Some(8))
        }
        async fn edit_laid(&self, _: u64, _: u64, msg: Laid) -> Result<(), LaidError> {
            self.laid("edit_laid", msg);
            Ok(())
        }
        async fn respond(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
            self.plain("respond", msg);
            Ok(())
        }
        async fn defer(&self, _: &InteractionRef) -> Result<(), String> {
            Err("defer".to_string())
        }
        async fn acknowledge(&self, _: &InteractionRef) -> Result<(), String> {
            Err("acknowledge".to_string())
        }
        async fn ask_pin(&self, _: &InteractionRef, form: Form) -> Result<(), String> {
            Err(form.custom_id)
        }
        async fn followup(&self, _: &InteractionRef, msg: Outgoing) -> Result<(), String> {
            self.plain("followup", msg);
            Ok(())
        }
        async fn answer_deferred(&self, _: &InteractionRef, msg: Laid) -> Result<(), LaidError> {
            self.laid("answer_deferred", msg);
            Ok(())
        }
        async fn followup_laid(&self, _: &InteractionRef, msg: Laid) -> Result<(), LaidError> {
            self.laid("followup_laid", msg);
            Ok(())
        }
    }

    const OWN: &str = "kureha:send:1";

    fn plain() -> Outgoing {
        let button = |id: &str| Button {
            custom_id: id.to_string(),
            label: "x".to_string(),
        };
        Outgoing {
            text: OWN.to_string(),
            buttons: vec![button(OWN), button(STOP_ID)],
        }
    }

    /// A button in a row of its own, one in a frame, and stop.
    fn laid() -> Laid {
        let button = |id: &str| json!({"type": 2, "label": "x", "custom_id": id});
        Laid {
            components: json!([
                {"type": 10, "content": OWN},
                {"type": 17, "components": [{"type": 1, "components": [button(OWN)]}]},
                {"type": 1, "components": [button(OWN), button(STOP_ID)]},
            ]),
            plain: plain(),
        }
    }

    /// Calls every way out there is, the edits on message `id`.
    async fn all_ways(discord: &impl Discord, id: u64) {
        discord.send(2, plain()).await.unwrap();
        assert_eq!(discord.send_note(2, plain()).await, Ok(Some(7)));
        discord.edit(2, id, plain()).await.unwrap();
        discord.send_laid(2, laid()).await.unwrap();
        assert_eq!(discord.send_laid_note(2, laid()).await, Ok(Some(8)));
        discord.edit_laid(2, id, laid()).await.unwrap();
        discord.respond(&at(), plain()).await.unwrap();
        discord.followup(&at(), plain()).await.unwrap();
        discord.answer_deferred(&at(), laid()).await.unwrap();
        discord.followup_laid(&at(), laid()).await.unwrap();
        // These carry no button.
        assert_eq!(discord.open_dm(1).await, Ok(2));
        assert_eq!(discord.defer(&at()).await, Err("defer".to_string()));
        let acknowledged = discord.acknowledge(&at()).await;
        assert_eq!(acknowledged, Err("acknowledge".to_string()));
        let form = Form {
            custom_id: "kureha:answer-form:1".to_string(),
            title: String::new(),
            label: String::new(),
            hint: String::new(),
            least: 1,
            most: 2,
        };
        let asked = discord.ask_pin(&at(), form.clone()).await;
        assert_eq!(asked, Err(form.custom_id));
    }

    #[tokio::test]
    async fn every_way_out_puts_the_life_on_every_button_but_stop() {
        // The last message of before, and the first after it.
        for (id, edited) in [(100, BEFORE), (101, LIFE)] {
            let seen = Arc::new(Seen::default());
            all_ways(&Lived::new(seen.clone(), Some(life())), id).await;
            let calls = seen.0.lock().unwrap();
            assert_eq!(calls.len(), 10);
            for (call, ids) in calls.iter() {
                let life = match call.starts_with("edit") {
                    true => edited,
                    false => LIFE,
                };
                let with = format!("{OWN}~{life}");
                let stop = STOP_ID.to_string();
                let want = match call.contains("laid") || *call == "answer_deferred" {
                    true => vec![with.clone(), with.clone(), stop.clone(), with.clone(), stop],
                    false => vec![with, stop],
                };
                assert_eq!(*ids, want, "{call} {id}");
            }
        }
        let seen = Arc::new(Seen::default());
        all_ways(&Lived::new(seen.clone(), None), 1).await;
        let calls = seen.0.lock().unwrap();
        let mut ids = calls.iter().flat_map(|(_, ids)| ids);
        assert!(ids.all(|id| id == OWN || id == STOP_ID));
    }

    // ---- the mark

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kureha-life-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn now() -> Timestamp {
        "2026-12-26T01:00:00Z".parse().unwrap()
    }

    /// One start on the record.
    fn start(db: &Path) -> Result<Life, Error> {
        settle(&store::open(db).unwrap(), db, now(), |_, _| Ok(()))
    }

    #[test]
    fn a_life_goes_on_only_with_a_mark_that_reads_and_is_of_this_file() {
        let d = dir("mark");
        let db = d.join("kureha.db");
        let mark = d.join("kureha.db.mark");
        let mut life = start(&db).unwrap();
        for _ in 0..3 {
            assert_eq!(start(&db).unwrap(), life);
        }
        let mode = std::fs::metadata(&mark).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600);

        // Of the name, the inode and the time in the mark that stands.
        type Bad = fn(&str, &str, &str) -> String;
        let bad: [(&str, Bad); 6] = [
            ("empty", |_, _, _| String::new()),
            ("cut", |n, i, t| format!("{HEAD}{n} {i} {t}")),
            ("more", |n, i, t| format!("{HEAD}{n} {i} {t}\nx")),
            ("another name", |n, i, t| {
                format!("{HEAD}{} {i} {t}\n", "0".repeat(n.len()))
            }),
            ("another inode", |n, i, t| format!("{HEAD}{n} {i}0 {t}\n")),
            ("another time", |n, i, t| format!("{HEAD}{n} {i} {t}0\n")),
        ];
        for (what, bad) in bad {
            let good = std::fs::read_to_string(&mark).unwrap();
            let own = good.strip_prefix(HEAD).unwrap();
            let parts: Vec<&str> = own.trim_end().split(' ').collect();
            assert_eq!(own, format!("{} {} {}\n", parts[0], parts[1], parts[2]));
            std::fs::write(&mark, bad(parts[0], parts[1], parts[2])).unwrap();
            let next = start(&db).unwrap();
            assert_ne!(next, life, "{what}");
            assert_eq!(start(&db).unwrap(), next, "{what}: the start after it");
            life = next;
        }
        std::fs::remove_file(&mark).unwrap();
        assert_ne!(start(&db).unwrap(), life, "no mark");
    }

    #[test]
    fn a_mark_that_cannot_be_read_or_written_ends_the_start() {
        let d = dir("unusable");
        let db = d.join("kureha.db");
        start(&db).unwrap();
        let mark = d.join("kureha.db.mark");
        std::fs::remove_file(&mark).unwrap();
        std::fs::create_dir(&mark).unwrap();
        let said = start(&db).unwrap_err().to_string();
        assert!(said.contains("kureha.db.mark"), "{said}");
        std::fs::remove_dir(&mark).unwrap();
        // What stands where the mark is written first.
        std::fs::create_dir(d.join("kureha.db.mark.tmp")).unwrap();
        assert!(start(&db).is_err());
    }

    /// The mark to delete is the one beside the record itself, and an error names that one.
    #[test]
    fn a_record_named_by_a_link_has_its_mark_beside_the_record() {
        let d = dir("link").canonicalize().unwrap();
        std::fs::create_dir(d.join("real")).unwrap();
        let (db, link) = (d.join("real/kureha.db"), d.join("other.db"));
        let life = start(&db).unwrap();
        std::os::unix::fs::symlink(&db, &link).unwrap();
        assert_eq!(start(&link).unwrap(), life);
        assert!(!d.join("other.db.mark").exists());

        let mark = d.join("real/kureha.db.mark");
        std::fs::remove_file(&mark).unwrap();
        assert_ne!(start(&link).unwrap(), life);
        std::fs::remove_file(&mark).unwrap();
        std::fs::create_dir(&mark).unwrap();
        let said = start(&link).unwrap_err().to_string();
        assert!(said.contains(&mark.display().to_string()), "{said}");
    }

    /// The record may be opened by a link that has the name of the mark or of its first form.
    #[test]
    fn a_link_with_the_marks_name_is_never_replaced_or_removed() {
        for name in ["kureha.db.mark", "kureha.db.mark.tmp"] {
            let d = dir("link-name");
            let (db, link) = (d.join("kureha.db"), d.join(name));
            drop(store::open(&db).unwrap());
            std::os::unix::fs::symlink(&db, &link).unwrap();
            for _ in 0..2 {
                assert!(start(&link).is_err(), "{name}");
                assert_eq!(std::fs::read_link(&link).unwrap(), db, "{name}");
            }
            store::open(&db).unwrap();
        }
    }

    /// Neither replaced, removed nor waited for, at a first start and at a later one.
    #[test]
    fn what_is_no_mark_in_its_place_ends_the_start_and_stays() {
        for name in ["kureha.db.mark", "kureha.db.mark.tmp"] {
            for later in [false, true] {
                for (what, words) in [
                    ("a database", "SQLite format 3\0".repeat(400)),
                    ("a small file", "a note\n".to_string()),
                    ("a long file that begins as a mark", HEAD.repeat(100)),
                ] {
                    let d = dir("no-mark");
                    let (db, there) = (d.join("kureha.db"), d.join(name));
                    if later {
                        start(&db).unwrap();
                    }
                    std::fs::write(&there, &words).unwrap();
                    assert!(start(&db).is_err(), "{name}: {what}, {later}");
                    assert_eq!(std::fs::read_to_string(&there).unwrap(), words);
                }
                // A pipe, whose reader would wait for ever.
                let d = dir("pipe");
                let (db, there) = (d.join("kureha.db"), d.join(name));
                if later {
                    start(&db).unwrap();
                    let _ = std::fs::remove_file(&there);
                }
                let c = std::ffi::CString::new(there.as_os_str().as_bytes()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
                assert!(start(&db).is_err(), "{name}: a pipe, {later}");
                assert!(there.symlink_metadata().is_ok());
            }
        }
        // What a kill left of a marking is taken away.
        let d = dir("left");
        let db = d.join("kureha.db");
        let life = start(&db).unwrap();
        for left in ["", "kure", "kureha-mark 0123"] {
            std::fs::write(d.join("kureha.db.mark.tmp"), left).unwrap();
            assert_eq!(start(&db).unwrap(), life, "{left}");
        }
    }

    /// The same file, the same numbers, kinds and times of the events: only the random name differs.
    #[test]
    fn two_histories_from_one_copy_are_told_apart() {
        let d = dir("histories");
        let (db, copy) = (d.join("kureha.db"), d.join("copy"));
        start(&db).unwrap();
        std::fs::copy(&db, &copy).unwrap();
        let first = start(&db).unwrap();
        let events = |db: &Path| -> Vec<String> {
            let conn = store::open(db).unwrap();
            let mut stmt = conn
                .prepare("SELECT id || ' ' || at || ' ' || kind || ' ' || detail FROM event")
                .unwrap();
            let rows = stmt.query_map([], |r| r.get(0)).unwrap();
            rows.map(Result::unwrap).collect()
        };
        let one = events(&db);
        let mark_of_one = std::fs::read(d.join("kureha.db.mark")).unwrap();
        // The other history, in the same file: written over in place, and marked once as the first.
        std::fs::write(&db, std::fs::read(&copy).unwrap()).unwrap();
        mark(&store::open(&db).unwrap(), &db, now()).unwrap();
        assert_eq!(events(&db), one);
        std::fs::write(d.join("kureha.db.mark"), mark_of_one).unwrap();
        assert_ne!(start(&db).unwrap(), first);
    }

    /// A marking that ended between its two writes: refused once too often, never too seldom.
    #[test]
    fn a_kill_between_the_event_and_the_mark_counts_as_put_back() {
        let d = dir("kill");
        let db = d.join("kureha.db");
        let life = start(&db).unwrap();
        let conn = store::open(&db).unwrap();
        store::append(&conn, now(), MARKED, &approval::random_hex(), "").unwrap();
        let next = start(&db).unwrap();
        assert_ne!(next, life);
        assert_eq!(start(&db).unwrap(), next);
    }

    /// What a start with an older record writes besides is written with the life, or neither is.
    #[test]
    fn a_start_whose_other_writes_fail_begins_no_life() {
        let d = dir("renew");
        let db = d.join("kureha.db");
        let conn = store::open(&db).unwrap();
        let failed = settle(&conn, &db, now(), |c, _| {
            store::append(c, now(), "made_up", "", "")?;
            Err(Error::Command("no".to_string()))
        });
        assert!(failed.is_err());
        let events: i64 = conn
            .query_row("SELECT count(*) FROM event", [], |r| r.get(0))
            .unwrap();
        assert_eq!(events, 0);
        assert!(!d.join("kureha.db.mark").exists());
    }

    #[test]
    fn a_life_knows_the_highest_message_of_before() {
        let d = dir("highest");
        let db = d.join("kureha.db");
        let conn = store::open(&db).unwrap();
        conn.execute_batch(
            "INSERT INTO decision
                 (account, title, what, why, words, decided_on, drafted_by, state, made_at, name,
                  channel, message_id, form, drawn, adrift, owed)
             VALUES (1, 't', 'w', '', '[]', '2026-12-26', 'kureha/ai', 'draft',
                     '2026-12-26T00:00:00Z', 'a.b', 2, 77, 'laid', 'draft', 0, '');",
        )
        .unwrap();
        assert_eq!(start(&db).unwrap().before, 77);
    }
}
