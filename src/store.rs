//! kureha's own SQLite file. Only kureha opens it; its schema is versioned by `user_version`.

use crate::Error;
pub(crate) use crate::makiba::{
    PROGRAM as SOURCE, TURNED_BACK, TURNED_OFF, Turn, away, show_anew, turn,
};
use crate::screen::{self, Pending};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::path::{Path, PathBuf};

/// The migrations, in order; the database's `user_version` counts those applied.
const MIGRATIONS: &[&str] = &[
    "CREATE TABLE observation (
        id                 INTEGER PRIMARY KEY,
        source_id          INTEGER NOT NULL,
        version            TEXT NOT NULL,
        part               TEXT NOT NULL,
        task_id            TEXT,
        project            TEXT,
        recommended_answer TEXT,
        stop_kind          TEXT,
        asked_at           TEXT,
        observed_at        TEXT NOT NULL,
        UNIQUE (source_id, version)
    );",
    // The event log: append-only, which the triggers hold even against a stray statement.
    "CREATE TABLE event (
        id     INTEGER PRIMARY KEY,
        at     TEXT NOT NULL,
        kind   TEXT NOT NULL,
        \"ref\"  TEXT NOT NULL,
        detail TEXT NOT NULL
    );
    CREATE TRIGGER event_is_append_only_u BEFORE UPDATE ON event
        BEGIN SELECT RAISE(ABORT, 'event is append-only'); END;
    CREATE TRIGGER event_is_append_only_d BEFORE DELETE ON event
        BEGIN SELECT RAISE(ABORT, 'event is append-only'); END;",
    // What the last good read showed: one row per entry, naming the observation of the version it
    // showed. An entry that comes back after a `gone` is a new observation of the same version,
    // told apart by `appearance` (how many times that version came back), so the database still
    // refuses a second row for one (source_id, version, appearance). The rows present at the
    // upgrade are the latest observation of each entry.
    "CREATE TABLE observation_new (
        id                 INTEGER PRIMARY KEY,
        source_id          INTEGER NOT NULL,
        version            TEXT NOT NULL,
        part               TEXT NOT NULL,
        task_id            TEXT,
        project            TEXT,
        recommended_answer TEXT,
        stop_kind          TEXT,
        asked_at           TEXT,
        observed_at        TEXT NOT NULL,
        appearance         INTEGER NOT NULL DEFAULT 0,
        -- The observation the entry was present at, at another version, when this was recorded:
        -- taking the record back puts the entry back to it. NULL: it was absent before.
        prev_present       INTEGER,
        UNIQUE (source_id, version, appearance)
    );
    INSERT INTO observation_new
        (id, source_id, version, part, task_id, project, recommended_answer, stop_kind,
         asked_at, observed_at)
        SELECT id, source_id, version, part, task_id, project, recommended_answer, stop_kind,
               asked_at, observed_at FROM observation;
    DROP TABLE observation;
    ALTER TABLE observation_new RENAME TO observation;
    CREATE TABLE present (
        source_id      INTEGER PRIMARY KEY,
        observation_id INTEGER NOT NULL
    );
    INSERT INTO present (source_id, observation_id)
        SELECT source_id, MAX(id) FROM observation GROUP BY source_id;",
    // The pending-list DMs, kept from their queueing to their send, so that a kill between the
    // two loses none: `queued` rows are sent at the next start. `sent` and `dropped` are final.
    "CREATE TABLE notice (
        id         INTEGER PRIMARY KEY,
        state      TEXT NOT NULL CHECK (state IN ('queued', 'sent', 'dropped')),
        body       TEXT NOT NULL,
        created_at TEXT NOT NULL,
        sent_at    TEXT,
        CHECK ((state = 'sent') = (sent_at IS NOT NULL))
    );",
    // Each model call, written down before it starts: what the day's cap counts. IF NOT EXISTS:
    // a test puts a database back to an older version with this table still in it.
    "CREATE TABLE IF NOT EXISTS model_start (
        id INTEGER PRIMARY KEY,
        at TEXT NOT NULL
    );",
    // The gate, one row: closed by a stop, opened by the person's resume word, read at start.
    // While closed, the counters add up what the stops dropped, for the resume reply.
    "CREATE TABLE IF NOT EXISTS gate (
        id              INTEGER PRIMARY KEY CHECK (id = 1),
        open            INTEGER NOT NULL CHECK (open IN (0, 1)),
        dropped_sends   INTEGER NOT NULL DEFAULT 0,
        dropped_notices INTEGER NOT NULL DEFAULT 0,
        stopped_calls   INTEGER NOT NULL DEFAULT 0
    );
    INSERT OR IGNORE INTO gate (id, open) VALUES (1, 1);",
    // kureha#44: an entry the person put off, as a row with the time it comes back (decision D4);
    // the observations each notice names, which its put-off buttons act on; and which notices
    // return a put-off entry, with their event reference. IF NOT EXISTS: a test puts a database
    // back to an older version with these tables still in it.
    "CREATE TABLE IF NOT EXISTS promise (
        id             INTEGER PRIMARY KEY,
        observation_id INTEGER NOT NULL,
        review_at      TEXT NOT NULL,
        state          TEXT NOT NULL CHECK (state IN ('waiting', 'returned', 'gone', 'replaced')),
        made_by        TEXT NOT NULL,
        interaction    INTEGER,
        UNIQUE (interaction, observation_id)
    );
    CREATE TABLE IF NOT EXISTS notice_entry (
        notice_id      INTEGER NOT NULL,
        observation_id INTEGER NOT NULL,
        PRIMARY KEY (notice_id, observation_id)
    );
    CREATE TABLE IF NOT EXISTS return_notice (
        notice_id INTEGER PRIMARY KEY,
        \"ref\"     TEXT NOT NULL
    );",
    // kureha#75: the message a sent notice with put-off buttons became, so that its buttons can
    // be taken off once none of its entries waits; `buttons_off` is set once that edit is done.
    "CREATE TABLE IF NOT EXISTS notice_message (
        notice_id   INTEGER PRIMARY KEY,
        channel     INTEGER NOT NULL,
        message_id  INTEGER NOT NULL,
        buttons_off INTEGER NOT NULL DEFAULT 0 CHECK (buttons_off IN (0, 1))
    );",
    // kureha#47: what the person and kureha said in the DM, written by the program alone;
    // `stopped` marks an answer a stop ended before it was given (its body is empty).
    "CREATE TABLE IF NOT EXISTS utterance (
        id      INTEGER PRIMARY KEY,
        at      TEXT NOT NULL,
        who     TEXT NOT NULL CHECK (who IN ('person', 'kureha')),
        body    TEXT NOT NULL,
        stopped INTEGER NOT NULL DEFAULT 0 CHECK (stopped IN (0, 1))
    );",
    // kureha#45: each list time of each day, once: its slot (`<date> <HH:MM>` in the person's
    // zone) is written when the list was queued, found empty or capped, so a restart does not
    // send it again. `notice_id` is the morning list's notice; NULL when none was queued.
    "CREATE TABLE IF NOT EXISTS list_slot (
        slot      TEXT PRIMARY KEY,
        notice_id INTEGER
    );",
    // kureha#86: the tables the later phases need, all in one migration so that no later Issue
    // appends one, and an account on every row. Nothing reads or writes these tables yet. After
    // this SQL, `migrate` gives every table that has none an `account` column, default 1, so the
    // rows already there belong to the one account there is (`add_account_columns`). The new
    // tables name the account with no default: a writer must give it. IF NOT EXISTS: a test puts
    // a database back to an older version with these tables still in it.
    ACCOUNTS_SQL,
    // kureha#123 (`docs/observation-sources.md`): where an observation from a source other than
    // makiba lives. One shared table with a text source id, a version, a body and the time the
    // body expired (its row stays then, so its version is not read in again as new); makiba's
    // `observation` and `present` are left as they are. A matter names a makiba entry or one of
    // these rows, never both; `deleted` says which source row forget removed. Nothing reads or
    // writes any of this yet. The account column is written here: `add_account_columns` runs
    // only at its own version. The added columns come from `add_source_columns` after this SQL.
    // IF NOT EXISTS: a test puts a database back to an older version with this table still in it.
    // AUTOINCREMENT: forget deletes a row and keeps the handover and `deleted` rows that name its
    // id, so an id is never used again for another message.
    "CREATE TABLE IF NOT EXISTS source_observation (
        id              INTEGER PRIMARY KEY AUTOINCREMENT,
        account         INTEGER NOT NULL DEFAULT 1,
        source          TEXT NOT NULL,
        source_ref      TEXT NOT NULL,
        version         TEXT NOT NULL,
        body            TEXT NOT NULL,
        detail          TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(detail)),
        observed_at     TEXT NOT NULL,
        body_expired_at TEXT,
        UNIQUE (account, source, source_ref, version)
    );",
    // kureha#149: the draft content an approval was offered (`offered`, what a DM showed) and
    // bound against (`bound`), in a table whose rows forget can delete; the `approval_offered`
    // and `approval_bound` events name a row by id and hold none of it. Only
    // `src/bot/approval.rs` writes or deletes these rows. Nothing to move: no event of either
    // kind was written before this version (no draft is written outside the tests). No index: a
    // test drops `account` from every table, which an index on it would refuse. IF NOT EXISTS: a
    // test puts a database back to an older version with this table still in it. AUTOINCREMENT:
    // the events keep naming a deleted row's id, so an id is never used again.
    "CREATE TABLE IF NOT EXISTS approval_shown (
        id             INTEGER PRIMARY KEY AUTOINCREMENT,
        account        INTEGER NOT NULL,
        draft_id       INTEGER NOT NULL,
        kind           TEXT NOT NULL CHECK (kind IN ('offered', 'bound')),
        body           TEXT NOT NULL,
        recipients     TEXT NOT NULL CHECK (json_valid(recipients)),
        source_version TEXT,
        at             TEXT NOT NULL
    );",
    // kureha#96: forget deletes rows that other records still name by id (a send names its
    // approval, the draft events name `matter@<id>`), so an id must never be given to a later
    // row: `matter`, `draft` and `approval` are rebuilt with AUTOINCREMENT by
    // `add_autoincrement` after this (empty) SQL. Their rows and ids are kept.
    "SELECT 1;",
    // kureha#193: which `source_observation` rows a draft was written from (the mail its matter
    // names and the thread mails handed with it), so forget can delete a stored draft of another
    // mail that was written from a forgotten one. Ids only. Only `draft::store` writes a row, in
    // the transaction of the draft's own insert; only `forget::forget` deletes them, with the
    // draft. A draft stored before this version has no row: nothing tells what it was written
    // from. `account` is in no key or index: a test drops it from every table. IF NOT EXISTS: a
    // test puts a database back to an older version with this table still in it.
    "CREATE TABLE IF NOT EXISTS draft_source (
        account               INTEGER NOT NULL,
        draft_id              INTEGER NOT NULL,
        source_observation_id INTEGER NOT NULL,
        PRIMARY KEY (draft_id, source_observation_id)
    );
    CREATE INDEX IF NOT EXISTS draft_source_row ON draft_source (source_observation_id);",
    // kureha#195: the claims a draft makes (kureha#177): which value in its body comes from which
    // `source_observation` row. `value` can hold what a mail said, so `forget::forget` deletes the
    // rows with the draft on every path that deletes one. `draft::store` alone writes it, and the
    // gate's checks read it (`checked.rs`). A `source_observation_id` of 0 is a claim that named
    // no mail the executor was handed.
    // `account` is in no key or index: a test drops it from every table. IF NOT EXISTS: a test
    // puts a database back to an older version with this table still in it.
    "CREATE TABLE IF NOT EXISTS draft_claim (
        account               INTEGER NOT NULL,
        draft_id              INTEGER NOT NULL,
        claim                 TEXT NOT NULL,
        value                 TEXT NOT NULL,
        source_observation_id INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS draft_claim_draft ON draft_claim (draft_id);",
    // kureha#228: which of the day's model calls were about mail, for mail's share of them:
    // `add_mail_column` adds `model_start.mail` after this (empty) SQL. A call written down
    // before this version counts as not about mail.
    "SELECT 1;",
    // kureha#231: `deleted.message_key`, a hash of a forgotten mail's `Message-ID`, so that its
    // copy in another folder is not read in again: `add_message_key` adds it after this (empty)
    // SQL. NULL: the mail gave none, or was forgotten before this version (the connector fills
    // it when it meets that mail again).
    "SELECT 1;",
    // kureha#271: `notice.layout`, the data a laid-out DM is drawn from (`bot/layout.rs`; NULL:
    // it has none); `notice_message.form`, how Discord took the message (`laid`, or `plain` for
    // the stand-in of a refused layout; NULL: it never had a layout), which decides how it can be
    // edited; `notice_message.shown`, its words as Discord last took them, for the page.
    // `add_layout_columns` adds them after this (empty) SQL.
    "SELECT 1;",
    // kureha#9: the person's yes or no by a button (`bot/answer.rs`, which alone writes the rows
    // of `person_action`). `answer_card`: an entry that a DM offers the buttons on, under a random
    // `name` that its buttons carry, with the version shown; `drawn` is the state its message
    // shows, so that an edit Discord did not take is made again. `person_action`: one press. The
    // second index allows one for an entry and version that is on its way, taken, or of which
    // nobody knows. Neither row is ever deleted. `account` is in no key or index: a test drops it
    // from every table. IF NOT EXISTS: a test puts a database back to an older version with these
    // tables still in it.
    "CREATE TABLE IF NOT EXISTS answer_card (
        id        INTEGER PRIMARY KEY AUTOINCREMENT,
        account   INTEGER NOT NULL,
        name      TEXT NOT NULL UNIQUE,
        notice_id INTEGER NOT NULL,
        entry_id  INTEGER NOT NULL,
        version   TEXT NOT NULL,
        drawn     TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS answer_card_notice ON answer_card (notice_id);
    CREATE TABLE IF NOT EXISTS person_action (
        id          INTEGER PRIMARY KEY AUTOINCREMENT,
        account     INTEGER NOT NULL,
        interaction INTEGER NOT NULL UNIQUE,
        card_id     INTEGER NOT NULL,
        entry_id    INTEGER NOT NULL,
        version     TEXT NOT NULL,
        answer      TEXT NOT NULL,
        pressed_at  TEXT NOT NULL,
        state       TEXT NOT NULL,
        exit_code   INTEGER,
        result_at   TEXT
    );
    CREATE INDEX IF NOT EXISTS person_action_entry ON person_action (entry_id, version);
    CREATE UNIQUE INDEX IF NOT EXISTS person_action_once ON person_action (entry_id, version)
        WHERE answer <> 'explain' AND state IN ('pressed', 'calling', 'taken', 'unknown');",
    // kureha#277: the PIN that answers an entry which lets something through, as a salted hash of
    // `rounds` rounds (`bot/pin.rs` alone writes it). At most one row, never deleted. `wrong`: the
    // tries since the last right one; `locked_at`, and it alone, says that the answer buttons are
    // off; `notice_id`: the DM that tells of it. As above, `account` is in no key and a database
    // put back to an older version may have the table.
    "CREATE TABLE IF NOT EXISTS answer_pin (
        id        INTEGER PRIMARY KEY AUTOINCREMENT,
        account   INTEGER NOT NULL,
        salt      BLOB NOT NULL,
        hash      BLOB NOT NULL,
        rounds    INTEGER NOT NULL,
        set_at    TEXT NOT NULL,
        wrong     INTEGER NOT NULL,
        locked_at TEXT,
        notice_id INTEGER
    );",
    // kureha#276: a press that asks for more explanation is a `person_action` with the answer
    // `explain`, allowed once for an entry and version beside a yes or no, so each has an index of
    // its own. `explained_notice`: the notice that brings the explanation a request asked for.
    // `add_yes_no_column` adds `answer_card.yes_no` after this SQL. As above, `account` is in no
    // key and a database put back to an older version may have the table; for such a one, which can
    // hold both kinds of press, `person_action_once` above leaves `explain` out as well.
    "DROP INDEX IF EXISTS person_action_once;
    CREATE UNIQUE INDEX IF NOT EXISTS person_action_answered_once
        ON person_action (entry_id, version)
        WHERE answer <> 'explain' AND state IN ('pressed', 'calling', 'taken', 'unknown');
    CREATE UNIQUE INDEX IF NOT EXISTS person_action_explain_once
        ON person_action (entry_id, version)
        WHERE answer = 'explain' AND state IN ('pressed', 'calling', 'taken', 'unknown');
    CREATE TABLE IF NOT EXISTS explained_notice (
        id        INTEGER PRIMARY KEY AUTOINCREMENT,
        account   INTEGER NOT NULL,
        action_id INTEGER NOT NULL,
        notice_id INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS explained_notice_action ON explained_notice (action_id);",
    // kureha#317: every path the outside program's folder was ever given by or led to. The model
    // children are refused each (`desk_folder.rs`), so no row is ever changed, and the person's own
    // command alone removes one (`kureha folders`, kureha#342). As above,
    // `account` is in no key and a database put back to an older version may have the table.
    "CREATE TABLE IF NOT EXISTS desk_folder (
        id      INTEGER PRIMARY KEY AUTOINCREMENT,
        account INTEGER NOT NULL,
        path    TEXT NOT NULL UNIQUE,
        at      TEXT NOT NULL
    );",
    // kureha#359: what the person asked in the DM to be told of, and when (`bot/remind.rs`, which
    // alone writes both tables, a forget apart). `name` is random and what a button names the row
    // by. `state`: asked (a card waits for a press), waiting (for its time), told, later (told, and put
    // off to `due_at`), done, cancelled, declined, lapsed. `choices`: of a card, its times and how it
    // asks, as JSON; else ''. `due_at`: the instant, NULL while asked. `due_local`: the date and clock
    // time as shown, NULL for a distance. `late`: 1 once found late for `due_at`; a put-off sets it
    // back. `reminder_notice`: the DMs of a reminder; `what` is card, receipt, due or past (a due one
    // of a time put off since), `due_at` the time it speaks of, '' for a card. As above, `account` is
    // in no key and a database put back to an older version may have the tables.
    "CREATE TABLE IF NOT EXISTS reminder (
        id        INTEGER PRIMARY KEY AUTOINCREMENT,
        account   INTEGER NOT NULL,
        name      TEXT NOT NULL UNIQUE,
        body      TEXT NOT NULL,
        state     TEXT NOT NULL,
        choices   TEXT NOT NULL,
        due_at    TEXT,
        due_local TEXT,
        late      INTEGER NOT NULL,
        made_at   TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS reminder_notice (
        notice_id   INTEGER PRIMARY KEY,
        account     INTEGER NOT NULL,
        reminder_id INTEGER NOT NULL,
        what        TEXT NOT NULL,
        due_at      TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS reminder_notice_of ON reminder_notice (reminder_id);",
    // kureha#390: one row for each text handed, or offered, to the outside program (`gate/job.rs`,
    // which alone writes it; `docs/outside-job.md`, section 8). `key`: random, what the program
    // knows the job by. `minutes` to `stop_hours`: the limits of its card, never changed. `desk`,
    // `folder`: the program's name and folder on the card. `command`: a JSON array. `called_at`:
    // the hand-over, never changed once the text is out; `wait_from`: where its waits begin.
    // `cancel_asked_at`, `forgotten_at`: marks, never taken back. `asked_no`: the number of the
    // last question about the job, `asked_at` when the one under way began. Amounts in millionths.
    // As above, `account` is in no key and an older database may have the table.
    "CREATE TABLE IF NOT EXISTS job (
        id                INTEGER PRIMARY KEY AUTOINCREMENT,
        account           INTEGER NOT NULL,
        key               TEXT NOT NULL UNIQUE,
        request           TEXT NOT NULL,
        state             TEXT NOT NULL,
        made_at           TEXT NOT NULL,
        minutes           INTEGER NOT NULL,
        cost_limit_micros INTEGER NOT NULL,
        currency          TEXT NOT NULL,
        wait_hours        INTEGER NOT NULL,
        stop_work_minutes INTEGER NOT NULL,
        stop_hours        INTEGER NOT NULL,
        desk              TEXT NOT NULL,
        folder            TEXT NOT NULL,
        command           TEXT NOT NULL,
        called_at         TEXT,
        wait_from         TEXT,
        taken             INTEGER NOT NULL,
        worked_seconds    INTEGER NOT NULL,
        cost_micros       INTEGER NOT NULL,
        cost_final        INTEGER NOT NULL,
        page              TEXT,
        reason            TEXT,
        ended_at          TEXT,
        cancel_asked_at   TEXT,
        cancel_why        TEXT,
        forgotten_at      TEXT,
        asked_no          INTEGER NOT NULL,
        asked_at          TEXT
    );",
    // kureha#353: the new work the person asks for in the DM (`gate/request.rs`, which alone writes
    // it). `receiver`: the name of who is to take it. `key`: random, what the text is handed over
    // under; in no DM, log line or event. `text`: what the card shows and what is handed over.
    // `taken_out`: how many hidden characters it had. `state`: offered (a card waits for a press),
    // calling (handed over, its end not known yet), held, refused, unknown, dismissed; `why`: of the
    // last, and of held how far it has come since (late, taken, ended; kureha#381). `run`: the run of
    // kureha that made it calling. `name`: random, of the newest card's buttons or of the button that
    // repeats an unknown end. `message_id`: the card, NULL while none is known. `form`: how it is made.
    // `drawn`: the state it shows. `told_at`: when the DM of the state it is in went. As above,
    // `account` is in no key and a database put back to an older version may have the table.
    "CREATE TABLE IF NOT EXISTS request (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        account    INTEGER NOT NULL,
        receiver   TEXT NOT NULL,
        key        TEXT NOT NULL UNIQUE,
        text       TEXT NOT NULL,
        taken_out  INTEGER NOT NULL,
        state      TEXT NOT NULL,
        why        TEXT NOT NULL,
        state_at   TEXT NOT NULL,
        run        TEXT NOT NULL,
        made_at    TEXT NOT NULL,
        name       TEXT NOT NULL,
        channel    INTEGER NOT NULL,
        message_id INTEGER,
        form       TEXT NOT NULL,
        drawn      TEXT NOT NULL,
        told_at    TEXT
    );",
    // kureha#319: the card of a look-up in the DM, one for each row of `job` that has one
    // (`gate/job_card.rs`, which alone writes it). `name`: random, of the newest card's buttons.
    // `message_id`: the card, NULL while none is known. `form`: laid or plain. `drawn`: what it is
    // known to show, NULL while that is not known. `note`, `note_at`: why the last press handed
    // nothing over, in kureha's words, and when it came. As above, `account` is in no key and a
    // database put back to an older version may have the table.
    "CREATE TABLE IF NOT EXISTS job_card (
        job_id     INTEGER PRIMARY KEY,
        account    INTEGER NOT NULL,
        name       TEXT NOT NULL,
        channel    INTEGER NOT NULL,
        message_id INTEGER,
        form       TEXT NOT NULL,
        drawn      TEXT,
        note       TEXT,
        note_at    TEXT
    );",
    // kureha#355: what the person decided (`gate/decision.rs`, which alone writes both tables).
    // `title`, `what`, `why`, `words` (a JSON array): written once, afterwards only emptied.
    // `decided_on`: the person's day as the message arrived; `until_day`: the last one it holds, NULL
    // for no end. `drafted_by`: as OKF names an actor. `state`: draft, confirmed, declined, forgotten;
    // the last two hold no text. `name`: random, of the newest card's buttons. `message_id`: the card,
    // NULL while none is known. `form`: laid or least. `drawn`: the state the card shows. `adrift`: how
    // many cards may be in Discord whose message is not known. `failed_since`: since when the edit of the
    // card has failed. `owed`: what the person is still to be told of the card, refused or left.
    // `decision_source`: what a decision was drafted from; `ref` and `at`: the id and the time of an
    // `utterance`, whose id is used again; `main`: the person's own message. As above, `account` is in no
    // key and a database put back to an older version may have the tables.
    "CREATE TABLE IF NOT EXISTS decision (
        id           INTEGER PRIMARY KEY AUTOINCREMENT,
        account      INTEGER NOT NULL,
        title        TEXT NOT NULL,
        what         TEXT NOT NULL,
        why          TEXT NOT NULL,
        words        TEXT NOT NULL,
        decided_on   TEXT NOT NULL,
        until_day    TEXT,
        drafted_by   TEXT NOT NULL,
        state        TEXT NOT NULL,
        made_at      TEXT NOT NULL,
        confirmed_at TEXT,
        name         TEXT NOT NULL,
        channel      INTEGER NOT NULL,
        message_id   INTEGER,
        form         TEXT NOT NULL,
        drawn        TEXT NOT NULL,
        adrift       INTEGER NOT NULL,
        failed_since TEXT,
        owed         TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS decision_source (
        id          INTEGER PRIMARY KEY,
        decision_id INTEGER NOT NULL,
        account     INTEGER NOT NULL,
        kind        TEXT NOT NULL,
        ref         INTEGER NOT NULL,
        at          TEXT NOT NULL,
        main        INTEGER NOT NULL
    );",
    // kureha#375: a told reminder stays open until the person marks it done. `reminder_press`: the
    // greatest interaction id of the presses on "done" and "later" of one, so that the last holds.
    // `reminder_listed`: the reminders a morning list names; `alone`: 1 when it holds nothing else,
    // and so takes no place of the day's cap. Its rows are never changed or deleted. Told before this
    // counts as done; one whose DM never went out is still to be told. As above, `account` is in no
    // key and a database put back to an older version may have the tables.
    "CREATE TABLE IF NOT EXISTS reminder_press (
        reminder_id INTEGER PRIMARY KEY,
        account     INTEGER NOT NULL,
        newest      INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS reminder_listed (
        id          INTEGER PRIMARY KEY,
        account     INTEGER NOT NULL,
        notice_id   INTEGER NOT NULL,
        reminder_id INTEGER NOT NULL,
        alone       INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS reminder_listed_of ON reminder_listed (reminder_id);
    UPDATE reminder SET state = 'done' WHERE state = 'told' AND EXISTS (
        SELECT 1 FROM reminder_notice k JOIN notice n ON n.id = k.notice_id
        WHERE k.reminder_id = reminder.id AND k.what = 'due' AND k.due_at = reminder.due_at
          AND n.state = 'sent');",
    // kureha#453: whose words may be in an answer (`gate/decision_answer.rs`, which alone writes it). One
    // row for each recorded answer that was handed a decision or carried one: `ref` and `at` are the
    // answer's `utterance`, whose id is used again; `decisions` a JSON array of numbers, each of a decision
    // that has its text. `decision_source.kind` is from here on also `decision`: the draft may hold words
    // of decision `ref`, made at `at`.
    "CREATE TABLE IF NOT EXISTS decision_handed (
        id        INTEGER PRIMARY KEY,
        account   INTEGER NOT NULL,
        ref       INTEGER NOT NULL,
        at        TEXT NOT NULL,
        decisions TEXT NOT NULL
    );",
    // kureha#379: what a deletion of a reminder can be taken back by. `name`: of the deletion, in its
    // button; `was`: the reminder's state before it; `until`: when its words go. The row, which holds no
    // word, stays after that, so that the button can still say why, and goes with a forget. A reminder
    // that is deleted is `deleted` until then, and `cancelled` after. As above, `account` is in no key and
    // a database put back to an older version may have the table.
    "CREATE TABLE IF NOT EXISTS reminder_deleted (
        reminder_id INTEGER PRIMARY KEY,
        account     INTEGER NOT NULL,
        name        TEXT NOT NULL UNIQUE,
        was         TEXT NOT NULL,
        until       TEXT NOT NULL
    );",
    // kureha#455: which decision takes the place of which (`gate/decision.rs` alone writes it). While
    // `pressed_at` is null, `new_id` is a draft whose card asks about `old_id`; from the person's press on
    // it is what replaced it, and one alone can have. No word is in it. A decision's number is never given
    // out again, so a row stays true when `new_id` was forgotten. As above, `account` is in no key and a
    // database put back to an older version may have the table.
    "CREATE TABLE IF NOT EXISTS decision_replace (
        new_id     INTEGER PRIMARY KEY,
        account    INTEGER NOT NULL,
        old_id     INTEGER NOT NULL,
        pressed_at TEXT
    );
    CREATE UNIQUE INDEX IF NOT EXISTS decision_replaced_once
        ON decision_replace (old_id) WHERE pressed_at IS NOT NULL;",
    // kureha#320: `add_telling_columns` adds `job.progress`, the program's last word on a job under way
    // (waiting, working or question), and `job.told_at`, when Discord had taken the last part of what the
    // person is told of the job's end. Written once and never taken back. `job.passed_sum` and
    // `job.passed_month`: the month's sum and its amount as the job's real cost came to be known, where
    // the one was above the other.
    "",
    // kureha#354: the person's permission to ask an AI outside in a talk (`gate/talk_permission.rs` alone
    // writes it). A row begins as an offer, which allows nothing; `given_at` is the person's press on the
    // local page, `told_at` when Discord took the DM about it. `offer_until` and `until`: when the offer
    // and the permission end. `ended_why`: day, word, command, newer, put_back. No word of the person is
    // in it. A number is never given out again. As above, `account` is in no key and a database put back to
    // an older version may have the table.
    "CREATE TABLE IF NOT EXISTS talk_permission (
        id           INTEGER PRIMARY KEY AUTOINCREMENT,
        account      INTEGER NOT NULL,
        kind         TEXT NOT NULL,
        terms        INTEGER NOT NULL,
        desk         TEXT NOT NULL,
        folder       TEXT NOT NULL,
        currency     TEXT NOT NULL,
        minutes      INTEGER NOT NULL,
        cost_micros  INTEGER NOT NULL,
        month_micros INTEGER NOT NULL,
        chars        INTEGER NOT NULL,
        last_day     TEXT NOT NULL,
        made_at      TEXT NOT NULL,
        offer_until  TEXT NOT NULL,
        until        TEXT NOT NULL,
        given_at     TEXT,
        told_at      TEXT,
        ended_at     TEXT,
        ended_why    TEXT
    );",
    // kureha#451: `add_handover_row_state` adds `handover.row_state`. Null: written before this version.
    // 0, as every writer leaves it: the row it names has not been deleted since. 1: it has
    // (`bot::forget::rows_gone`). The ids of `utterance` and `about_you` are used again after a delete, so
    // an id alone does not say that a handover is of the row that has it now.
    "",
    // kureha#322: `add_withheld_column` adds `job.withheld_at`, when the person held back the page of a job
    // that was done and not told. Written once and never taken back; `page` is emptied with it.
    "",
];

/// The version whose migration adds `job.withheld_at`.
const WITHHELD_VERSION: i64 = 36;

/// Adds the column; one that is there already (a database put back to an older version) is left as it is.
fn add_withheld_column(tx: &rusqlite::Transaction) -> Result<(), Error> {
    let there: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('job') WHERE name = 'withheld_at')",
        [],
        |r| r.get(0),
    )?;
    if !there {
        tx.execute_batch("ALTER TABLE job ADD COLUMN withheld_at TEXT;")?;
    }
    Ok(())
}

/// The version whose migration adds the column of [`add_handover_row_state`].
const HANDOVER_ROW_VERSION: i64 = 35;

/// Adds `handover.row_state`; where it is there already (a database put back to an older version) the
/// rows keep theirs. A handover of an id that no row has now is of a deleted one.
fn add_handover_row_state(tx: &rusqlite::Transaction) -> Result<(), Error> {
    let there: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('handover') WHERE name = 'row_state')",
        [],
        |r| r.get(0),
    )?;
    if !there {
        // The default is for the rows written from here on; those there are were before it.
        tx.execute_batch(
            "ALTER TABLE handover ADD COLUMN row_state INTEGER DEFAULT 0;
             UPDATE handover SET row_state = NULL;",
        )?;
    }
    tx.execute_batch(
        "UPDATE handover SET row_state = 1
         WHERE (source_table = 'utterance' AND source_id NOT IN (SELECT id FROM utterance))
            OR (source_table = 'about_you' AND source_id NOT IN (SELECT id FROM about_you));",
    )?;
    Ok(())
}

/// The version whose migration adds the columns of [`add_telling_columns`].
const TELLING_VERSION: i64 = 33;

/// Adds the four columns; one that is there already (a database put back to an older version) is left as
/// it is.
fn add_telling_columns(tx: &rusqlite::Transaction) -> Result<(), Error> {
    for (column, kind) in [
        ("progress", "TEXT"),
        ("told_at", "TEXT"),
        ("passed_sum", "INTEGER"),
        ("passed_month", "INTEGER"),
    ] {
        let there: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('job') WHERE name = ?1)",
            [column],
            |r| r.get(0),
        )?;
        if !there {
            tx.execute_batch(&format!("ALTER TABLE job ADD COLUMN {column} {kind};"))?;
        }
    }
    Ok(())
}

/// The version whose migration adds `answer_card.yes_no`.
const YES_NO_VERSION: i64 = 22;

/// Adds `answer_card.yes_no`: whether the card has yes and no buttons, as every older one has, or
/// only the one that asks for more explanation. One that is there already is left as it is.
fn add_yes_no_column(tx: &rusqlite::Transaction) -> Result<(), Error> {
    let there: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('answer_card') WHERE name = 'yes_no')",
        [],
        |r| r.get(0),
    )?;
    if !there {
        tx.execute_batch("ALTER TABLE answer_card ADD COLUMN yes_no INTEGER NOT NULL DEFAULT 1;")?;
    }
    Ok(())
}

/// The version whose migration adds the columns of a laid-out DM.
const LAYOUT_VERSION: i64 = 19;

/// Adds the columns of a laid-out DM; one that is there already (a database put back to an older
/// version) is left as it is.
fn add_layout_columns(tx: &rusqlite::Transaction) -> Result<(), Error> {
    for (table, column) in [
        ("notice", "layout"),
        ("notice_message", "form"),
        ("notice_message", "shown"),
    ] {
        let there: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
            [table, column],
            |r| r.get(0),
        )?;
        if !there {
            tx.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT;"))?;
        }
    }
    Ok(())
}

/// The version whose migration adds `deleted.message_key`.
const MESSAGE_KEY_VERSION: i64 = 18;

/// Adds `deleted.message_key`; one that is there already (a database put back to an older
/// version) is left as it is.
fn add_message_key(tx: &rusqlite::Transaction) -> Result<(), Error> {
    let there: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('deleted') WHERE name = 'message_key')",
        [],
        |r| r.get(0),
    )?;
    if !there {
        tx.execute_batch("ALTER TABLE deleted ADD COLUMN message_key TEXT;")?;
    }
    Ok(())
}

/// The version whose migration adds `model_start.mail`.
const MAIL_CALLS_VERSION: i64 = 17;

/// Adds `model_start.mail`; one that is there already (a database put back to an older version)
/// is left as it is.
fn add_mail_column(tx: &rusqlite::Transaction) -> Result<(), Error> {
    let there: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('model_start') WHERE name = 'mail')",
        [],
        |r| r.get(0),
    )?;
    if !there {
        tx.execute_batch(
            "ALTER TABLE model_start
             ADD COLUMN mail INTEGER NOT NULL DEFAULT 0 CHECK (mail IN (0, 1));",
        )?;
    }
    Ok(())
}

/// The version whose migration gives `matter`, `draft` and `approval` AUTOINCREMENT ids.
const AUTOINCREMENT_VERSION: i64 = 14;

/// Rebuilds `matter`, `draft` and `approval` with `INTEGER PRIMARY KEY AUTOINCREMENT`, from
/// their own stored definitions (so the columns that later migrations added are kept) and with
/// every row and id as it was. A table that has AUTOINCREMENT already is left as it is.
fn add_autoincrement(tx: &rusqlite::Transaction) -> Result<(), Error> {
    for table in ["matter", "draft", "approval"] {
        let sql: String = tx.query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |r| r.get(0),
        )?;
        if sql.to_uppercase().contains("AUTOINCREMENT") {
            continue;
        }
        let (Some(open), Some(key)) = (sql.find('('), sql.find("INTEGER PRIMARY KEY")) else {
            return Err(Error::Command(format!(
                "cannot read the definition of {table}"
            )));
        };
        let body = &sql[open..];
        let key = key - open;
        let end = key + "INTEGER PRIMARY KEY".len();
        let rebuilt = format!(
            "CREATE TABLE {table}_new {}INTEGER PRIMARY KEY AUTOINCREMENT{}",
            &body[..key],
            &body[end..]
        );
        tx.execute_batch(&format!(
            "{rebuilt};
             INSERT INTO {table}_new SELECT * FROM {table};
             DROP TABLE {table};
             ALTER TABLE {table}_new RENAME TO {table};"
        ))?;
    }
    Ok(())
}

/// The version whose migration adds `source_observation` and the columns that name its rows.
const SOURCES_VERSION: i64 = 12;

/// The columns kureha#123 adds to tables of an older migration: a matter names a source row
/// (never together with a makiba entry), and a deleted row says which source row it was. A column
/// that is there already (a database put back to an older version) is left as it is.
fn add_source_columns(tx: &rusqlite::Transaction) -> Result<(), Error> {
    const COLUMNS: &[(&str, &str, &str)] = &[
        (
            "matter",
            "source_observation_id",
            "INTEGER CHECK (source_observation_id IS NULL OR observation_id IS NULL)",
        ),
        ("deleted", "source", "TEXT"),
        ("deleted", "source_ref", "TEXT"),
        ("deleted", "version", "TEXT"),
    ];
    for (table, column, definition) in COLUMNS {
        let there: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
            [table, column],
            |r| r.get(0),
        )?;
        if !there {
            tx.execute_batch(&format!(
                "ALTER TABLE \"{table}\" ADD COLUMN \"{column}\" {definition};"
            ))?;
        }
    }
    Ok(())
}

/// The version whose migration adds the account column to every table.
const ACCOUNTS_VERSION: i64 = 11;

/// The tables of kureha#86 (see `docs/design-concept.md`); times are RFC 3339 text.
const ACCOUNTS_SQL: &str = "
    -- The accounts; the one there is, account 1, is what every older row belongs to.
    CREATE TABLE IF NOT EXISTS account (
        account INTEGER PRIMARY KEY NOT NULL,
        label   TEXT
    );
    INSERT OR IGNORE INTO account (account, label) VALUES (1, NULL);
    -- A matter the front agent opened (such as a mail that needs a reply); one executor each.
    CREATE TABLE IF NOT EXISTS matter (
        id             INTEGER PRIMARY KEY,
        account        INTEGER NOT NULL,
        kind           TEXT NOT NULL,
        summary        TEXT NOT NULL,
        observation_id INTEGER,
        state          TEXT NOT NULL CHECK (state IN ('open', 'done', 'dropped')),
        written_by     TEXT NOT NULL CHECK (written_by IN ('ai', 'person')),
        created_at     TEXT NOT NULL,
        closed_at      TEXT
    );
    -- A draft an executor wrote for a matter; `recipients` is a JSON array.
    CREATE TABLE IF NOT EXISTS draft (
        id             INTEGER PRIMARY KEY,
        account        INTEGER NOT NULL,
        matter_id      INTEGER NOT NULL,
        body           TEXT NOT NULL,
        recipients     TEXT NOT NULL CHECK (json_valid(recipients)),
        source_version TEXT,
        method_id      INTEGER,
        written_at     TEXT NOT NULL
    );
    -- The person's approval, bound to the content it was given for: its own copy of the body,
    -- the recipients and the source version, which the gate compares a send against.
    CREATE TABLE IF NOT EXISTS approval (
        id             INTEGER PRIMARY KEY,
        account        INTEGER NOT NULL,
        draft_id       INTEGER NOT NULL,
        body           TEXT NOT NULL,
        recipients     TEXT NOT NULL CHECK (json_valid(recipients)),
        source_version TEXT,
        by             TEXT NOT NULL CHECK (by IN ('discord_button', 'screen')),
        interaction    INTEGER UNIQUE,
        at             TEXT NOT NULL,
        revoked_at     TEXT
    );
    -- Each send, numbered (AUTOINCREMENT: a number is never used twice). `send_after` ends the
    -- undo window; `unknown` is a send whose result is unknown, never sent again.
    CREATE TABLE IF NOT EXISTS send (
        number      INTEGER PRIMARY KEY AUTOINCREMENT,
        account     INTEGER NOT NULL,
        approval_id INTEGER NOT NULL,
        kind        TEXT NOT NULL,
        connector   TEXT NOT NULL,
        operation   TEXT NOT NULL,
        state       TEXT NOT NULL
                    CHECK (state IN ('waiting', 'cancelled', 'sent', 'failed', 'unknown')),
        queued_at   TEXT NOT NULL,
        send_after  TEXT NOT NULL,
        done_at     TEXT,
        result      TEXT
    );
    -- Each kind's step on the delegation ladder: 'show_only', 'delayed' or 'delegated'. No
    -- CHECK: whether two of the steps merge is still open in the design concept.
    CREATE TABLE IF NOT EXISTS kind_stage (
        account INTEGER NOT NULL,
        kind    TEXT NOT NULL,
        stage   TEXT NOT NULL,
        since   TEXT NOT NULL,
        PRIMARY KEY (account, kind)
    );
    -- The track record per kind: one row per sample shown to the person, written only from the
    -- person's own operation.
    CREATE TABLE IF NOT EXISTS track_record (
        id          INTEGER PRIMARY KEY,
        account     INTEGER NOT NULL,
        kind        TEXT NOT NULL,
        draft_id    INTEGER,
        send_number INTEGER,
        stage       TEXT NOT NULL,
        edited      INTEGER NOT NULL CHECK (edited IN (0, 1)),
        edit_amount INTEGER NOT NULL,
        by          TEXT NOT NULL CHECK (by IN ('discord_button', 'screen')),
        at          TEXT NOT NULL
    );
    -- The person's absences, which put every kind back to 'show_only' while they last.
    CREATE TABLE IF NOT EXISTS absence (
        id         INTEGER PRIMARY KEY,
        account    INTEGER NOT NULL,
        starts_at  TEXT NOT NULL,
        ends_at    TEXT,
        written_by TEXT NOT NULL CHECK (written_by IN ('person', 'program')),
        note       TEXT
    );
    -- Methods (writing samples and step drafts), versioned, chosen by kind by the program.
    CREATE TABLE IF NOT EXISTS method (
        id          INTEGER PRIMARY KEY,
        account     INTEGER NOT NULL,
        name        TEXT NOT NULL,
        version     INTEGER NOT NULL,
        kind        TEXT NOT NULL,
        form        TEXT NOT NULL CHECK (form IN ('sample', 'steps')),
        body        TEXT NOT NULL,
        summary     TEXT,
        state       TEXT NOT NULL CHECK (state IN ('proposed', 'approved', 'retired')),
        proposed_at TEXT NOT NULL,
        approved_at TEXT,
        retired_at  TEXT,
        UNIQUE (account, name, version)
    );
    -- \"About you\": proposed (by the AI or the person), real only once the person confirmed it,
    -- with the date; a correction is a new row that `replaces` the old one.
    CREATE TABLE IF NOT EXISTS about_you (
        id           INTEGER PRIMARY KEY,
        account      INTEGER NOT NULL,
        body         TEXT NOT NULL,
        state        TEXT NOT NULL
                     CHECK (state IN ('proposed', 'confirmed', 'rejected', 'replaced')),
        proposed_by  TEXT NOT NULL CHECK (proposed_by IN ('ai', 'person')),
        proposed_at  TEXT NOT NULL,
        confirmed_at TEXT,
        replaces     INTEGER,
        CHECK ((state IN ('confirmed', 'replaced')) = (confirmed_at IS NOT NULL))
    );
    -- Where each connector last read up to, and when.
    CREATE TABLE IF NOT EXISTS connector_read (
        account      INTEGER NOT NULL,
        connector    TEXT NOT NULL,
        position     TEXT,
        last_read_at TEXT,
        PRIMARY KEY (account, connector)
    );
    -- Each record row handed to a model provider: what forget says which provider got.
    CREATE TABLE IF NOT EXISTS handover (
        id           INTEGER PRIMARY KEY,
        account      INTEGER NOT NULL,
        at           TEXT NOT NULL,
        provider     TEXT NOT NULL,
        model        TEXT,
        source_table TEXT NOT NULL,
        source_id    INTEGER NOT NULL
    );
    -- Money caps per day and per month, and what was spent; amounts in millionths of a unit.
    CREATE TABLE IF NOT EXISTS money_cap (
        account    INTEGER NOT NULL,
        period     TEXT NOT NULL CHECK (period IN ('day', 'month')),
        cap_micros INTEGER NOT NULL,
        currency   TEXT NOT NULL,
        PRIMARY KEY (account, period)
    );
    CREATE TABLE IF NOT EXISTS spend (
        id            INTEGER PRIMARY KEY,
        account       INTEGER NOT NULL,
        at            TEXT NOT NULL,
        provider      TEXT NOT NULL,
        model         TEXT,
        amount_micros INTEGER NOT NULL,
        currency      TEXT NOT NULL
    );
    -- The row forget keeps for each source row it deleted.
    CREATE TABLE IF NOT EXISTS deleted (
        id           INTEGER PRIMARY KEY,
        account      INTEGER NOT NULL,
        at           TEXT NOT NULL,
        source_table TEXT NOT NULL,
        source_id    INTEGER NOT NULL,
        forget_ref   TEXT
    );";

/// Gives every table without an `account` column one, `NOT NULL DEFAULT 1`: the rows already
/// there belong to account 1, and the writers that name no account keep writing account 1.
/// SQLite's own tables (`sqlite_%`) are left alone. A table that has the column already (a
/// database put back to an older version) is left as it is.
fn add_account_columns(tx: &rusqlite::Transaction) -> Result<(), Error> {
    let missing: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT m.name FROM sqlite_master m
             WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
               AND NOT EXISTS
                   (SELECT 1 FROM pragma_table_info(m.name) c WHERE c.name = 'account')
             ORDER BY m.name",
        )?;
        stmt.query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?
    };
    for table in missing {
        let quoted = table.replace('"', "\"\"");
        tx.execute_batch(&format!(
            "ALTER TABLE \"{quoted}\" ADD COLUMN account INTEGER NOT NULL DEFAULT 1;"
        ))?;
    }
    Ok(())
}

/// The kinds of event kureha writes.
pub mod kind {
    pub const OBSERVATION_RECORDED: &str = "observation_recorded";
    pub const NOTICE_QUEUED: &str = "notice_queued";
    pub const NOTICE_SENT: &str = "notice_sent";
    /// A queued notice the person's stop cancelled: it is not sent, not even after a restart.
    pub const NOTICE_DROPPED: &str = "notice_dropped";
    pub const SEND_FAILED: &str = "send_failed";
    /// Discord refused a DM's layout: its plain stand-in is sent, or the smallest edit made.
    pub const LAYOUT_REFUSED: &str = "layout_refused";
    pub const STOP: &str = "stop";
    pub const START: &str = "start";
    /// An entry the last good read showed and this one does not: answered, or otherwise gone.
    pub const GONE: &str = "gone";
    /// The source could not be read; written once when it turns unreadable, not at each failed
    /// read.
    pub const SOURCE_UNREADABLE: &str = "source_unreadable";
    /// The source was read again after a `source_unreadable`.
    pub const SOURCE_READABLE: &str = "source_readable";
    /// A start found the source not connected after a `source_unreadable`: that spell ends here.
    pub const SOURCE_OFF: &str = "source_off";
    pub const BACKUP_WRITTEN: &str = "backup_written";
    pub const BACKUP_FAILED: &str = "backup_failed";
    /// One model call; its detail is `duration_ms=<n> outcome=<what>`, its ref what it was for.
    pub const MODEL_CALL: &str = "model_call";
    /// A model call refused because the day's cap was used up; no child was started.
    pub const MODEL_CAP_REACHED: &str = "model_cap_reached";
    /// The person's resume word opened the gate; its detail is what the stops had dropped.
    pub const RESUME: &str = "resume";
    /// The person put an entry off; its detail is when it comes back, who made it and the
    /// interaction.
    pub const PROMISE_MADE: &str = "promise_made";
    /// A put-off entry came back at its time and a notice returning it was queued.
    pub const PROMISE_DUE: &str = "promise_due";
    /// A put-off entry's time came and the entry was gone: nothing is returned.
    pub const PROMISE_GONE: &str = "promise_gone";
    /// `kureha forget` deleted utterances; its detail is the count and the cut-off time.
    pub const FORGET: &str = "forget";
    /// The person took a folder out of `desk_folder` with `kureha folders` (kureha#342). Its ref is the
    /// number shown, its detail how many rows went; no path.
    pub const FOLDER_OPENED: &str = "folder_opened";
    /// A non-urgent notice (a morning list, a return of a put-off entry) was not sent because
    /// the day's cap of them was used up.
    pub const CAPPED: &str = "capped";
}

/// Who said an utterance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Person,
    Kureha,
}

impl Who {
    fn as_str(self) -> &'static str {
        match self {
            Who::Person => "person",
            Who::Kureha => "kureha",
        }
    }
}

/// One turn of the DM conversation, as recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Utterance {
    pub id: i64,
    pub at: Timestamp,
    pub who: Who,
    pub body: String,
    /// Kureha's answer that a stop ended before it was given; `body` is empty.
    pub stopped: bool,
}

/// Records one utterance and returns its id.
pub fn utterance_add(
    conn: &Connection,
    at: Timestamp,
    who: Who,
    body: &str,
    stopped: bool,
) -> Result<i64, Error> {
    conn.execute(
        "INSERT INTO utterance (at, who, body, stopped) VALUES (?1, ?2, ?3, ?4)",
        params![at.to_string(), who.as_str(), body, stopped],
    )?;
    Ok(conn.last_insert_rowid())
}

/// The turns before `before_id` that a prompt may carry: the newest ones, at most `turns` of
/// them and at most `chars` characters of body in all, oldest first. A turn that does not fit
/// ends the walk back, so the turns kept are always the unbroken latest ones.
pub fn utterances_before(
    conn: &Connection,
    before_id: i64,
    turns: usize,
    chars: usize,
) -> Result<Vec<Utterance>, Error> {
    let mut stmt = conn.prepare(
        "SELECT id, at, who, body, stopped FROM utterance WHERE id < ?1 ORDER BY id DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![before_id, turns as i64], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, bool>(4)?,
        ))
    })?;
    let mut out = Vec::new();
    let mut used = 0usize;
    for row in rows {
        let (id, at, who, body, stopped) = row?;
        used += body.chars().count();
        if used > chars {
            break;
        }
        out.push(Utterance {
            id,
            at: parse_time(&at)?,
            who: if who == "person" {
                Who::Person
            } else {
                Who::Kureha
            },
            body,
            stopped,
        });
    }
    out.reverse();
    Ok(out)
}

/// Deletes the utterances said before `before` and writes one `forget` event with the count, in
/// one transaction; returns the count.
pub fn forget_before(
    conn: &mut Connection,
    before: Timestamp,
    now: Timestamp,
) -> Result<usize, Error> {
    Ok(forget_before_listing(conn, before, now)?.0)
}

/// [`forget_before`], and the handovers to a model provider of the utterances it deleted
/// (kureha#181), read in the same transaction; the `handover` rows stay.
pub fn forget_before_listing(
    conn: &mut Connection,
    before: Timestamp,
    now: Timestamp,
) -> Result<(usize, Vec<crate::bot::forget::Handed>), Error> {
    let forgot = forget_all_before(conn, before, now)?;
    Ok((forgot.utterances, forgot.handed))
}

/// [`forget_talk`] for a caller that shows the person nothing: an error, with nothing deleted, when
/// that would ask.
pub fn forget_all_before(
    conn: &mut Connection,
    before: Timestamp,
    now: Timestamp,
) -> Result<Forgot, Error> {
    match forget_talk(conn, before, now, crate::bot::decision::Others::Unsaid)? {
        Before::Done(forgot) => Ok(forgot),
        Before::Asks(_) => Err(Error::Command(
            "nothing was forgotten: a confirmed decision would go too".into(),
        )),
    }
}

/// What [`forget_talk`] came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Before {
    Done(Forgot),
    /// Nothing was deleted: the person is to see the confirmed decisions that would go too, and to say
    /// so with their code (kureha#355).
    Asks(crate::bot::decision::Reached),
}

/// What [`forget_talk`] deleted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forgot {
    pub utterances: usize,
    /// The handovers to a model provider of those utterances, and of what went along with them.
    pub handed: Vec<crate::bot::forget::Handed>,
    /// The reminders that waited for their time, or were told or done (kureha#359).
    pub reminders: usize,
    /// Those of them whose time had not come.
    pub to_come: usize,
    /// The morning lists that named one of them and were still to be sent (kureha#375).
    pub lists: usize,
    /// The "about you" rows waiting for confirmation that it emptied (kureha#383).
    pub waiting: usize,
    /// The decisions made from them (kureha#355), and those that may hold the words of one of these.
    pub decisions: Vec<crate::bot::decision::Named>,
    /// The confirmed decisions among the last that the person kept (kureha#453).
    pub kept: Vec<crate::bot::decision::Named>,
    /// The numbers of the decisions that one of `decisions` had replaced (kureha#455).
    pub replaced: Vec<i64>,
    /// The later answers that may hold the words of one of `decisions`.
    pub answers: usize,
}

/// The whole of `kureha forget --before`, in one transaction: the utterances said before `before`,
/// the text of every waiting "about you" row made from one that is gone, every reminder asked
/// for before it, in any state, with the words in its DMs' rows, every decision made from one, and
/// every answer and decision that may hold the words of such a decision.
///
/// When a confirmed decision is among these, nothing is deleted unless `others` holds the code of
/// exactly the confirmed ones that would go, worked out again under the write lock.
pub fn forget_talk(
    conn: &mut Connection,
    before: Timestamp,
    now: Timestamp,
    others: crate::bot::decision::Others,
) -> Result<Before, Error> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let reached = crate::bot::decision::reached(&tx, before)?;
    if !reached.may_go(others) {
        return Ok(Before::Asks(reached));
    }
    // Times are RFC 3339 in UTC with the same shape, so text order is time order only when
    // compared as instants: read them back and compare.
    let mut ids = Vec::new();
    {
        let mut stmt = tx.prepare("SELECT id, at FROM utterance")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (id, at) = row?;
            if parse_time(&at)? < before {
                ids.push(id);
            }
        }
    }
    let gone = crate::bot::decision::forget_reached(&tx, &reached, others, &ids, now)?;
    for id in &ids {
        tx.execute("DELETE FROM utterance WHERE id = ?1", params![id])?;
    }
    // After the handovers were read, in `forget_reached`.
    crate::bot::forget::rows_gone(&tx, "utterance", &ids)?;
    crate::bot::decision_answer::drop_left(&tx)?;
    append(
        &tx,
        now,
        kind::FORGET,
        "utterance",
        &format!("count={} before={before}", ids.len()),
    )?;
    let waiting = crate::bot::about_you_ask::forget_waiting(&tx, now)?;
    let reminders = crate::bot::remind::forget_before(&tx, before, now)?;
    tx.commit()?;
    Ok(Before::Done(Forgot {
        utterances: ids.len(),
        handed: gone.handed,
        reminders: reminders.count,
        to_come: reminders.to_come,
        lists: reminders.lists,
        waiting,
        decisions: gone.decisions,
        kept: gone.kept,
        replaced: gone.replaced,
        answers: gone.answers,
    }))
}

/// What the stops dropped while the gate was closed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dropped {
    /// Waiting sends cancelled, pending-list DMs among them included.
    pub sends: u64,
    /// Pending-list DMs among those sends, marked `dropped`.
    pub notices: u64,
    /// Model processes asked to stop.
    pub calls: u64,
}

/// One line of the event log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub id: i64,
    pub at: Timestamp,
    pub kind: String,
    pub reference: String,
    pub detail: String,
}

/// The reference of the notice announcing the observations recorded at `at`.
pub fn notice_ref(at: Timestamp) -> String {
    format!("pending-dm@{at}")
}

/// The reference of the notice that brings an explanation of the observation of `entry`
/// (`<part>:<id>`) recorded at `at`: another than [`notice_ref`], since one read can queue both
/// (kureha#276).
pub fn explained_ref(at: Timestamp, entry: &str) -> String {
    format!("explained-dm@{at}#{entry}")
}

/// The reference of the queued notice `notice`, created at `at`, as it was queued.
pub fn queued_ref(conn: &Connection, notice: i64, at: Timestamp) -> Result<String, Error> {
    let explained: Option<(String, String)> = conn
        .query_row(
            "SELECT o.observed_at, o.part || ':' || o.source_id FROM notice_entry ne
             JOIN observation o ON o.id = ne.observation_id
             WHERE ne.notice_id = ?1
               AND EXISTS (SELECT 1 FROM explained_notice WHERE notice_id = ?1)",
            [notice],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match explained {
        Some((at, entry)) => explained_ref(parse_time(&at)?, &entry),
        None => notice_ref(at),
    })
}

/// When the person was told of an observation, from the events alone.
pub struct Told<'a> {
    queued: std::collections::HashMap<&'a str, Timestamp>,
    sent: std::collections::HashMap<&'a str, Timestamp>,
}

impl<'a> Told<'a> {
    pub fn of(events: &[&'a Event]) -> Told<'a> {
        let first = |kind: &str| {
            let mut first = std::collections::HashMap::new();
            for e in events.iter().filter(|e| e.kind == kind) {
                first.entry(e.reference.as_str()).or_insert(e.at);
            }
            first
        };
        Told {
            queued: first(kind::NOTICE_QUEUED),
            sent: first(kind::NOTICE_SENT),
        }
    }

    /// When the notice that announced the observation of `entry` recorded at `at` was first sent:
    /// the one of its explanation where the same write queued that one, else the one of the new
    /// entries of that read.
    pub fn at(&self, at: Timestamp, entry: &str) -> Option<Timestamp> {
        let explained = explained_ref(at, entry);
        let reference = match self.queued.get(explained.as_str()) {
            Some(queued) if *queued == at => explained,
            _ => notice_ref(at),
        };
        self.sent.get(reference.as_str()).copied()
    }
}

/// Appends one event. The only write of the `event` table.
pub fn append(
    conn: &Connection,
    at: Timestamp,
    kind: &str,
    reference: &str,
    detail: &str,
) -> Result<(), Error> {
    conn.execute(
        "INSERT INTO event (at, kind, \"ref\", detail) VALUES (?1, ?2, ?3, ?4)",
        params![at.to_string(), kind, reference, detail],
    )?;
    Ok(())
}

/// The events in the order they were written; with `since`, those at or after that time.
pub fn events(conn: &Connection, since: Option<Timestamp>) -> Result<Vec<Event>, Error> {
    let mut stmt = conn.prepare("SELECT id, at, kind, \"ref\", detail FROM event ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, at, kind, reference, detail) = row?;
        let at = parse_time(&at)?;
        if since.is_none_or(|s| at >= s) {
            out.push(Event {
                id,
                at,
                kind,
                reference,
                detail,
            });
        }
    }
    Ok(out)
}

/// A second connection kept for the event writes of the bot's sender and stop, which have no
/// connection of their own. A failed write goes to stderr: the event log never stops the work, but
/// for [`EventLog::source_off`], which only a start calls.
pub struct EventLog {
    conn: std::sync::Mutex<Connection>,
    /// The number of the `start` event this log wrote.
    started: std::sync::OnceLock<i64>,
}

/// Whether the log last said that the source is unreadable.
fn source_down(conn: &Connection) -> Result<bool, Error> {
    let last: Option<String> = conn
        .query_row(
            "SELECT kind FROM event WHERE kind IN (?1, ?2, ?3) ORDER BY id DESC LIMIT 1",
            params![
                kind::SOURCE_UNREADABLE,
                kind::SOURCE_READABLE,
                kind::SOURCE_OFF
            ],
            |r| r.get(0),
        )
        .optional()?;
    Ok(last.as_deref() == Some(kind::SOURCE_UNREADABLE))
}

/// Ends an unreadable spell the log still holds; writes nothing where there is none.
pub(crate) fn end_spell(conn: &Connection, now: Timestamp) -> Result<(), Error> {
    if source_down(conn)? {
        append(conn, now, kind::SOURCE_OFF, SOURCE, "")?;
    }
    Ok(())
}

/// Writes the gate row closed and ends each press on an answer button that has not reached makiba's
/// command yet. The waiting sends and the cards of requests are the caller's, in the same transaction.
pub(crate) fn close_gate(conn: &Connection, now: Timestamp) -> Result<(), Error> {
    let n = conn.execute("UPDATE gate SET open = 0 WHERE id = 1", [])?;
    if n != 1 {
        return Err(Error::Command("no gate row".into()));
    }
    crate::bot::answer::end_pressed(conn, now)?;
    Ok(())
}

impl EventLog {
    pub fn open(path: &Path) -> Result<Self, Error> {
        Ok(EventLog {
            conn: std::sync::Mutex::new(open(path)?),
            started: std::sync::OnceLock::new(),
        })
    }

    /// The number of this run's own `start` event; `None` when it could not be written.
    pub(crate) fn started(&self) -> Option<i64> {
        self.started.get().copied()
    }

    /// Runs `f` on the connection (kureha#101: the mail read and the awaited list of the morning
    /// list run on it).
    pub fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> T) -> T {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        f(&conn)
    }

    pub fn record(&self, kind: &str, reference: &str, detail: &str) {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        match append(&conn, Timestamp::now(), kind, reference, detail) {
            Ok(()) if kind == kind::START => {
                let _ = self.started.set(conn.last_insert_rowid());
            }
            Ok(()) => {}
            Err(e) => eprintln!("kureha: could not write the {kind} event: {e}"),
        }
    }

    /// Records one utterance of the DM conversation (see [`utterance_add`]).
    pub fn say(&self, who: Who, body: &str, stopped: bool) -> Result<i64, Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        utterance_add(&conn, Timestamp::now(), who, body, stopped)
    }

    /// The turns before `before_id` for a prompt (see [`utterances_before`]).
    pub fn said_before(
        &self,
        before_id: i64,
        turns: usize,
        chars: usize,
    ) -> Result<Vec<Utterance>, Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        utterances_before(&conn, before_id, turns, chars)
    }

    /// Writes down, before a model call starts, that it is about to: this is what the day's cap
    /// counts, so a call killed with the program is still counted after a restart. The caller
    /// starts no call when this fails.
    pub fn reserve_call(&self, at: Timestamp) -> Result<(), Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute(
            "INSERT INTO model_start (at) VALUES (?1)",
            params![at.to_string()],
        )?;
        Ok(())
    }

    /// As [`EventLog::reserve_call`], for a call about mail: it counts towards the day's cap and
    /// towards mail's share of it (kureha#228).
    pub fn reserve_mail_call(&self, at: Timestamp) -> Result<(), Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute(
            "INSERT INTO model_start (at, mail) VALUES (?1, 1)",
            params![at.to_string()],
        )?;
        Ok(())
    }

    /// How many model calls were written down at or after `since`.
    pub fn calls_since(&self, since: Timestamp) -> Result<u32, Error> {
        self.count_calls("SELECT at FROM model_start", since)
    }

    /// How many of them were about mail.
    pub fn mail_calls_since(&self, since: Timestamp) -> Result<u32, Error> {
        self.count_calls("SELECT at FROM model_start WHERE mail = 1", since)
    }

    /// How many of the times `sql` selects are at or after `since`.
    fn count_calls(&self, sql: &str, since: Timestamp) -> Result<u32, Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let times: Vec<String> = conn
            .prepare(sql)?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mut n: u32 = 0;
        for t in &times {
            if parse_time(t)? >= since {
                n = n.saturating_add(1);
            }
        }
        Ok(n)
    }

    /// Records that the source could (`readable`) or could not be read, writing an event only
    /// when that differs from what the log last said, so a long outage is one interval.
    pub fn source_read(&self, readable: bool) {
        let down = match self.with_conn(source_down) {
            Ok(down) => down,
            Err(e) => {
                eprintln!("kureha: could not read the source state: {e}");
                return;
            }
        };
        if readable && down {
            self.record(kind::SOURCE_READABLE, SOURCE, "");
        } else if !readable && !down {
            self.record(kind::SOURCE_UNREADABLE, SOURCE, "");
        }
    }

    /// Records that a start found the source not connected (kureha#360): it ends an unreadable
    /// spell the log still holds, and writes nothing where there is none. Nothing in that run tries
    /// it again, so what the record refuses is an error.
    pub fn source_off(&self) -> Result<(), Error> {
        self.with_conn(|conn| end_spell(conn, Timestamp::now()))
    }

    /// Whether the gate row says open. Read at start.
    pub fn gate_is_open(&self) -> Result<bool, Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let open: i64 = conn.query_row("SELECT open FROM gate WHERE id = 1", [], |r| r.get(0))?;
        Ok(open == 1)
    }

    /// Writes the gate closed. A stop calls this. In the same transaction every send waiting in
    /// its undo window is cancelled (kureha#105, `bot::gate::cancel_waiting`) and counted in
    /// `dropped_sends`, so that no send waits behind a closed gate, whatever happens before the
    /// stop is done; returns how many were cancelled. A press on an answer button that has not
    /// reached makiba's command yet ends in it too (kureha#9), and so does every card of a request
    /// that waits for a press (kureha#353).
    pub fn gate_closed(&self) -> Result<usize, Error> {
        Ok(self.gate_closed_with(None)?.0)
    }

    /// The same, and with `jobs`, the time of the stop, every job under way outside is marked as ended by
    /// it in that transaction (kureha#324); gives the marked ones too. `Jobs::stop` alone calls it with one.
    pub(crate) fn gate_closed_with(
        &self,
        jobs: Option<Timestamp>,
    ) -> Result<(usize, Vec<i64>), Error> {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn.transaction()?;
        close_gate(&tx, Timestamp::now())?;
        let jobs = jobs.map(|at| crate::bot::job::stop_all(&tx, at));
        let jobs = jobs.transpose()?.unwrap_or_default();
        let cancelled = crate::bot::gate::cancel_waiting(&tx, Timestamp::now())?;
        crate::bot::request::end_offered(&tx, Timestamp::now())?;
        tx.execute(
            "UPDATE gate SET dropped_sends = dropped_sends + ?1 WHERE id = 1",
            params![cancelled as i64],
        )?;
        tx.commit()?;
        Ok((cancelled, jobs))
    }

    /// Adds what one stop dropped to the closed gate's counters.
    pub fn gate_add_dropped(&self, d: Dropped) -> Result<(), Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute(
            "UPDATE gate SET dropped_sends = dropped_sends + ?1,
                             dropped_notices = dropped_notices + ?2,
                             stopped_calls = stopped_calls + ?3
             WHERE id = 1 AND open = 0",
            params![d.sends as i64, d.notices as i64, d.calls as i64],
        )?;
        Ok(())
    }

    /// Writes the gate open, with its `resume` event, in one transaction; returns what the stops
    /// had dropped and sets those counters back to 0. A card of a request that still waits is one a
    /// stop could not end, and ends here (kureha#353).
    pub fn gate_opened(&self) -> Result<Dropped, Error> {
        Ok(self.gate_opened_with(None)?.0)
    }

    /// The same, and with `owed`, the time of a stop whose mark on the jobs outside is not written yet,
    /// that mark comes first (kureha#324): both are written or neither. Gives the jobs marked here, and all
    /// that stops ended since the resume before.
    pub(crate) fn gate_opened_with(
        &self,
        owed: Option<Timestamp>,
    ) -> Result<(Dropped, Vec<i64>, Vec<crate::bot::job::Stopped>), Error> {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn.transaction()?;
        let marked = owed.map(|at| crate::bot::job::stop_all(&tx, at));
        let marked = marked.transpose()?.unwrap_or_default();
        let stopped = crate::bot::job::stopped_since_resume(&tx)?;
        crate::bot::request::end_offered(&tx, Timestamp::now())?;
        let d = tx.query_row(
            "SELECT dropped_sends, dropped_notices, stopped_calls FROM gate WHERE id = 1",
            [],
            |r| {
                Ok(Dropped {
                    sends: r.get::<_, i64>(0)?.max(0) as u64,
                    notices: r.get::<_, i64>(1)?.max(0) as u64,
                    calls: r.get::<_, i64>(2)?.max(0) as u64,
                })
            },
        )?;
        tx.execute(
            "UPDATE gate SET open = 1, dropped_sends = 0, dropped_notices = 0, stopped_calls = 0
             WHERE id = 1",
            [],
        )?;
        append(
            &tx,
            Timestamp::now(),
            kind::RESUME,
            "bot",
            &format!(
                "dropped_sends={} dropped_notices={} stopped_calls={}",
                d.sends, d.notices, d.calls
            ),
        )?;
        tx.commit()?;
        Ok((d, marked, stopped))
    }

    /// Marks a queued notice `sent`, with its `notice_sent` event, in one transaction; called
    /// once Discord has accepted the send. When the write fails the row stays `queued` and the
    /// notice is sent again at the next start: a second DM to the person is accepted (the rule
    /// that a send is never repeated is for sends to others).
    ///
    /// `message` is the (channel, message id) the send became, for a notice that carries the
    /// put-off buttons: kept so that they can be taken off later ([`EventLog::gone_buttons`]).
    /// `took` is what Discord took, for a notice that has a layout. Its words are not kept when a
    /// forget emptied the notice while Discord was taking it (kureha#273). Returns whether it was
    /// written.
    pub fn notice_sent(
        &self,
        id: i64,
        reference: &str,
        detail: &str,
        message: Option<(u64, u64)>,
        took: Option<&Took>,
    ) -> bool {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let sent = Sent {
            id,
            reference: reference.to_string(),
            detail: detail.to_string(),
            message,
            took: took.cloned(),
        };
        let mut write = || -> Result<(), Error> {
            let tx = conn.transaction()?;
            mark_sent(&tx, &sent, "queued", Timestamp::now())?;
            tx.commit()?;
            Ok(())
        };
        let written = write();
        if let Err(e) = &written {
            eprintln!("kureha: could not mark notice {id} sent: {e}");
        }
        written.is_ok()
    }

    /// The sent messages that still carry put-off buttons although none of the entries their
    /// notice names is present any more, oldest first. One whose text a forget emptied
    /// (kureha#205) is left out: there is no text to edit it to, so its buttons stay, and a press
    /// is answered that the entry is gone.
    pub fn gone_buttons(&self) -> Result<Vec<GoneButtons>, Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut stmt = conn.prepare(
            "SELECT m.notice_id, m.channel, m.message_id, n.body, m.form, n.layout
             FROM notice_message m JOIN notice n ON n.id = m.notice_id
             WHERE m.buttons_off = 0 AND n.state = 'sent' AND n.body <> ''
               AND EXISTS (SELECT 1 FROM notice_entry WHERE notice_id = m.notice_id)
               AND NOT EXISTS (
                   SELECT 1 FROM notice_entry ne
                   JOIN observation o ON o.id = ne.observation_id
                   JOIN present p ON p.source_id = o.source_id
                   WHERE ne.notice_id = m.notice_id)
             ORDER BY m.notice_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(GoneButtons {
                notice_id: r.get(0)?,
                channel: r.get::<_, i64>(1)? as u64,
                message_id: r.get::<_, i64>(2)? as u64,
                body: r.get(3)?,
                laid: r.get::<_, Option<String>>(4)?.map(|form| form == LAID),
                layout: lossy(r, 5)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Writes down that notice `id`'s message was edited to carry no buttons, and the words it
    /// has now when they changed; none are kept once a forget emptied the notice.
    pub fn buttons_taken_off(&self, id: i64, shown: Option<&str>) -> Result<(), Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute(
            "UPDATE notice_message SET buttons_off = 1, shown = CASE WHEN EXISTS (
                 SELECT 1 FROM notice WHERE id = ?1 AND body <> '') THEN coalesce(?2, shown) END
             WHERE notice_id = ?1",
            params![id, shown],
        )?;
        Ok(())
    }

    /// Marks the queued notices a stop cancelled `dropped`, each with a `notice_dropped` event,
    /// in one transaction; one that is no longer `queued` is left as it is, with no second event. On
    /// an error nothing is marked and the error is returned.
    pub fn notices_dropped(&self, dropped: &[(i64, String)]) -> Result<(), Error> {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn.transaction()?;
        let now = Timestamp::now();
        for (id, reference) in dropped {
            let marked = tx.execute(
                "UPDATE notice SET state = 'dropped' WHERE id = ?1 AND state = 'queued'",
                params![id],
            )?;
            if marked == 0 {
                continue;
            }
            append(
                &tx,
                now,
                kind::NOTICE_DROPPED,
                reference,
                "cancelled by stop",
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Marks every notice still `queued`, of any kind, `dropped` with a `notice_dropped` event
    /// each, in one transaction, and returns how many; the rows in `sending` are left (a send in
    /// flight, whose result is not known). A stop calls it once it has cancelled what the
    /// outbox holds: a row the outbox never held (no DM channel yet, a loop that had not handed
    /// it over) is cancelled too, so no restart and no resume sends it (kureha#166).
    pub fn queued_notices_dropped(&self, sending: &[i64]) -> Result<usize, Error> {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        // The write lock before the look: a row that is just being written, by work that asked for
        // the stops before this one came, is waited for and found (kureha#487).
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Timestamp::now();
        let mut ids: Vec<i64> = tx
            .prepare("SELECT id FROM notice WHERE state = 'queued' ORDER BY id")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        ids.retain(|id| !sending.contains(id));
        for id in &ids {
            tx.execute(
                "UPDATE notice SET state = 'dropped' WHERE id = ?1 AND state = 'queued'",
                params![id],
            )?;
            append(
                &tx,
                now,
                kind::NOTICE_DROPPED,
                &format!("notice@{id}"),
                "cancelled by stop",
            )?;
        }
        tx.commit()?;
        Ok(ids.len())
    }

    /// Puts off the entries notice `notice` names that are still present, to `review_at`, for
    /// the press `interaction`, in one transaction: each entry's `waiting` promise is
    /// `replaced`, then one `waiting` row and its `promise_made` event are written per entry. An
    /// entry is its makiba id: two observations of one id are one promise, of the newest.
    /// The same interaction again writes nothing and answers what it made the first time. While the
    /// source is [`away`] nothing is put off.
    pub fn put_off(
        &self,
        notice: i64,
        interaction: u64,
        review_at: Timestamp,
        made_by: &str,
        now: Timestamp,
    ) -> Result<PutOff, Error> {
        let interaction = interaction as i64;
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn.transaction()?;
        let made: Vec<String> = tx
            .prepare("SELECT review_at FROM promise WHERE interaction = ?1")?
            .query_map(params![interaction], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        if let Some(first) = made.first() {
            return Ok(PutOff::Made {
                n: made.len(),
                review_at: parse_time(first)?,
            });
        }
        if away(&tx)? {
            return Ok(PutOff::Away);
        }
        // The notice's observations whose entry is still present. `part` is of the row that
        // `MAX` picks, as SQLite documents.
        let entries: Vec<(i64, i64, String)> = tx
            .prepare(
                "SELECT MAX(o.id), o.source_id, o.part FROM notice_entry ne
                 JOIN observation o ON o.id = ne.observation_id
                 JOIN present p ON p.source_id = o.source_id
                 WHERE ne.notice_id = ?1 GROUP BY o.source_id ORDER BY 1",
            )?
            .query_map(params![notice], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        if entries.is_empty() {
            return Ok(PutOff::Gone);
        }
        for (obs, source_id, part) in &entries {
            tx.execute(
                "UPDATE promise SET state = 'replaced' WHERE state = 'waiting'
                 AND observation_id IN (SELECT id FROM observation WHERE source_id = ?1)",
                params![source_id],
            )?;
            tx.execute(
                "INSERT INTO promise (observation_id, review_at, state, made_by, interaction)
                 VALUES (?1, ?2, 'waiting', ?3, ?4)",
                params![obs, review_at.to_string(), made_by, interaction],
            )?;
            append(
                &tx,
                now,
                kind::PROMISE_MADE,
                &format!("{part}:{source_id}"),
                &format!("review_at={review_at} by={made_by} interaction={interaction}"),
            )?;
        }
        tx.commit()?;
        Ok(PutOff::Made {
            n: entries.len(),
            review_at,
        })
    }

    /// The earliest `review_at` of a `waiting` promise; none while the source is [`away`], when
    /// [`EventLog::return_due`] returns nothing.
    pub fn next_review(&self) -> Result<Option<Timestamp>, Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        if away(&conn)? {
            return Ok(None);
        }
        let times: Vec<String> = conn
            .prepare("SELECT review_at FROM promise WHERE state = 'waiting'")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mut next: Option<Timestamp> = None;
        for t in &times {
            let t = parse_time(t)?;
            if next.is_none_or(|n| t < n) {
                next = Some(t);
            }
        }
        Ok(next)
    }

    /// Fires every `waiting` promise due at `now`, in one transaction. An entry still present is
    /// `returned`, with its `promise_due` event and one queued return notice of its own (from
    /// `body`, given the entry's present observation and whether a button may still answer it, as
    /// far as earlier presses go); one no longer present is `gone`, with its `promise_gone` event.
    /// Returns how many notices were queued.
    ///
    /// A return that would pass the day's cap of non-urgent notices (`cap`) queues no notice and
    /// writes a `capped` event; its promise is `returned` all the same, and the entry is in the
    /// next morning list.
    ///
    /// While the source is [`away`] every promise stays `waiting`: the first read after it ends
    /// those that came due.
    pub fn return_due(
        &self,
        now: Timestamp,
        cap: Option<DayCap>,
        body: impl Fn(&Observation, bool) -> NoticeBody,
    ) -> Result<usize, Error> {
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn.transaction()?;
        if away(&tx)? {
            return Ok(0);
        }
        let waiting: Vec<(i64, String, i64, String)> = tx
            .prepare(
                "SELECT pr.id, pr.review_at, o.source_id, o.part FROM promise pr
                 JOIN observation o ON o.id = pr.observation_id
                 WHERE pr.state = 'waiting' ORDER BY pr.id",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        let mut queued = 0;
        for (id, review_at, source_id, part) in waiting {
            if parse_time(&review_at)? > now {
                continue;
            }
            let entry = format!("{part}:{source_id}");
            let present: Option<i64> = tx
                .query_row(
                    "SELECT observation_id FROM present WHERE source_id = ?1",
                    params![source_id],
                    |r| r.get(0),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    e => Err(e),
                })?;
            let Some(obs) = present else {
                tx.execute(
                    "UPDATE promise SET state = 'gone' WHERE id = ?1",
                    params![id],
                )?;
                append(
                    &tx,
                    now,
                    kind::PROMISE_GONE,
                    &entry,
                    &format!("promise {id}"),
                )?;
                continue;
            };
            tx.execute(
                "UPDATE promise SET state = 'returned' WHERE id = ?1",
                params![id],
            )?;
            append(
                &tx,
                now,
                kind::PROMISE_DUE,
                &entry,
                &format!("promise {id}"),
            )?;
            if let Some(cap) = cap
                && non_urgent_count(&tx, cap)? >= cap.limit
            {
                append(
                    &tx,
                    now,
                    kind::CAPPED,
                    &format!("promise-dm@{now}"),
                    &format!("return of {entry} cap={}", cap.limit),
                )?;
                continue;
            }
            let o = observation_by_id(&tx, obs)?;
            let open = crate::bot::answer::may_press(&tx, o.source_id, &o.version)?;
            let NoticeBody {
                text,
                layout,
                cards,
            } = body(&o, open);
            tx.execute(
                "INSERT INTO notice (state, body, created_at, layout)
                 VALUES ('queued', ?1, ?2, ?3)",
                params![text, now.to_string(), layout],
            )?;
            let notice = tx.last_insert_rowid();
            let reference = format!("promise-dm@{now}#{notice}");
            tx.execute(
                "INSERT INTO return_notice (notice_id, \"ref\") VALUES (?1, ?2)",
                params![notice, reference],
            )?;
            tx.execute(
                "INSERT INTO notice_entry (notice_id, observation_id) VALUES (?1, ?2)",
                params![notice, obs],
            )?;
            add_cards(&tx, notice, &cards)?;
            append(
                &tx,
                now,
                kind::NOTICE_QUEUED,
                &reference,
                &format!("return of {entry}"),
            )?;
            queued += 1;
        }
        tx.commit()?;
        Ok(queued)
    }

    /// How many times each entry was put off: its promises in any state (a press that replaces a
    /// waiting promise counts as another put-off), by the entry's makiba id.
    pub fn put_off_counts(&self) -> Result<std::collections::HashMap<i64, u32>, Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let counts = conn
            .prepare(
                "SELECT o.source_id, COUNT(*) FROM promise pr
                 JOIN observation o ON o.id = pr.observation_id GROUP BY o.source_id",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(counts)
    }

    /// The ids of the entries with a `waiting` promise: the ones the person put off.
    pub fn put_off_ids(&self) -> Result<std::collections::HashSet<i64>, Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let ids = conn
            .prepare(
                "SELECT DISTINCT o.source_id FROM promise pr
                 JOIN observation o ON o.id = pr.observation_id WHERE pr.state = 'waiting'",
            )?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(ids)
    }

    /// The ids of the entries the last good read of the announcer showed (`present`); none while the
    /// source is [`away`], when that read is an old one.
    pub fn present_ids(&self) -> Result<std::collections::HashSet<i64>, Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        if away(&conn)? {
            return Ok(Default::default());
        }
        let ids = conn
            .prepare("SELECT source_id FROM present")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(ids)
    }

    /// Whether list slot `slot` was already dealt with.
    pub fn slot_done(&self, slot: &str) -> Result<bool, Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM list_slot WHERE slot = ?1",
            params![slot],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    /// Deals with list slot `slot` once, in one transaction: with no `sources` (nothing pending
    /// and not put off) nothing is sent; past the day's cap (`cap`) nothing is queued and a
    /// `capped` event is written; else the morning list `body` is queued as a notice naming the
    /// present observation of each of `sources`. The slot is written in each case, so it is not
    /// dealt with again.
    pub fn queue_morning(
        &self,
        slot: &str,
        now: Timestamp,
        cap: DayCap,
        sources: &[i64],
        body: &str,
    ) -> Result<Morning, Error> {
        let mail = MailLines::default();
        self.queue_morning_with_awaited(slot, now, cap, sources, mail, None, body, None)
    }

    /// As [`EventLog::queue_morning`], where the mail lines (threads awaiting a reply, kureha#101,
    /// mail that needs a reply, kureha#139, mail that could not be read, kureha#150, and mail
    /// that waits for a model call, kureha#228) are part of `body` too:the list is empty only with no `sources` and no mail line. The notice names the present observation of each of
    /// `sources` only.
    ///
    /// `forgets` is [`last_forget`] from before the mail was read: when a mail was forgotten since
    /// (kureha#205), `body` may name it, so nothing is written and the slot stays open. `layout` is
    /// the list's layout as it is to be stored (kureha#273).
    #[allow(clippy::too_many_arguments)]
    pub fn queue_morning_with_awaited(
        &self,
        slot: &str,
        now: Timestamp,
        cap: DayCap,
        sources: &[i64],
        mail: MailLines,
        forgets: Option<i64>,
        body: &str,
        layout: Option<&str>,
    ) -> Result<Morning, Error> {
        let list = List {
            sources,
            mail,
            forgets,
            body,
            layout,
            reminders: Vec::new(),
            events: 0,
        };
        self.queue_list(slot, now, cap, &list, |_| Ok(true))
    }

    /// As [`EventLog::queue_morning_with_awaited`], of a list that can name reminders (kureha#375).
    /// One that does is queued past the cap too. `same` tells, in the transaction that writes the
    /// list, whether it would say the same of them now; if not, nothing is written and the slot stays
    /// open.
    pub(crate) fn queue_list(
        &self,
        slot: &str,
        now: Timestamp,
        cap: DayCap,
        list: &List,
        same: impl FnOnce(&Connection) -> Result<bool, Error>,
    ) -> Result<Morning, Error> {
        let List {
            sources,
            mail:
                MailLines {
                    awaited,
                    replies,
                    unread,
                    unjudged,
                },
            forgets,
            body,
            layout,
            ref reminders,
            events,
        } = *list;
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn.transaction()?;
        let done: i64 = tx.query_row(
            "SELECT COUNT(*) FROM list_slot WHERE slot = ?1",
            params![slot],
            |r| r.get(0),
        )?;
        if done > 0 {
            return Ok(Morning::Done);
        }
        if let Some(before) = forgets
            && last_forget(&tx)? != before
        {
            return Ok(Morning::Forgotten);
        }
        if !same(&tx)? {
            return Ok(Morning::Forgotten);
        }
        let reference = format!("morning-list@{slot}");
        let no_mail = awaited == 0 && replies == 0 && unread == 0 && unjudged == 0;
        let alone = sources.is_empty() && no_mail && events == 0;
        if alone && reminders.is_empty() {
            tx.execute("INSERT INTO list_slot (slot) VALUES (?1)", params![slot])?;
            tx.commit()?;
            return Ok(Morning::Empty);
        }
        if reminders.is_empty() && non_urgent_count(&tx, cap)? >= cap.limit {
            tx.execute("INSERT INTO list_slot (slot) VALUES (?1)", params![slot])?;
            append(
                &tx,
                now,
                kind::CAPPED,
                &reference,
                &format!("morning list cap={}", cap.limit),
            )?;
            tx.commit()?;
            return Ok(Morning::Capped);
        }
        tx.execute(
            "INSERT INTO notice (state, body, created_at, layout) VALUES ('queued', ?1, ?2, ?3)",
            params![body, now.to_string(), layout],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO list_slot (slot, notice_id) VALUES (?1, ?2)",
            params![slot, id],
        )?;
        for source in sources {
            tx.execute(
                "INSERT OR IGNORE INTO notice_entry (notice_id, observation_id)
                 SELECT ?1, observation_id FROM present WHERE source_id = ?2",
                params![id, source],
            )?;
        }
        for reminder in reminders {
            tx.execute(
                "INSERT INTO reminder_listed (account, notice_id, reminder_id, alone)
                 VALUES (1, ?1, ?2, ?3)",
                params![id, reminder, alone],
            )?;
        }
        let reference = format!("{reference}#{id}");
        append(&tx, now, kind::NOTICE_QUEUED, &reference, &{
            let mut detail = if replies > 0 {
                format!(
                    "morning list of {} entries and {awaited} awaited and {replies} needing a reply",
                    sources.len()
                )
            } else if awaited == 0 {
                format!("morning list of {} entries", sources.len())
            } else {
                format!(
                    "morning list of {} entries and {awaited} awaited",
                    sources.len()
                )
            };
            if unread > 0 {
                detail.push_str(&format!(" and {unread} unread"));
            }
            if unjudged > 0 {
                detail.push_str(&format!(" and {unjudged} unjudged"));
            }
            if !reminders.is_empty() {
                detail.push_str(&format!(" and {} reminders", reminders.len()));
            }
            if events > 0 {
                detail.push_str(&format!(" and {events} events"));
            }
            detail
        })?;
        tx.commit()?;
        Ok(Morning::Queued { id, reference })
    }

    /// The morning-list notices still `queued`, oldest first. The morning loop alone sends
    /// these, never [`queued_notices`], so a list is not handed to the sender twice.
    pub fn queued_morning(&self) -> Result<Vec<QueuedReturn>, Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let rows = conn
            .prepare(
                "SELECT n.id, n.body, s.slot, n.layout FROM notice n
                 JOIN list_slot s ON s.notice_id = n.id
                 WHERE n.state = 'queued' ORDER BY n.id",
            )?
            .query_map([], |r| {
                let id: i64 = r.get(0)?;
                let slot: String = r.get(2)?;
                Ok(QueuedReturn {
                    id,
                    body: r.get(1)?,
                    reference: format!("morning-list@{slot}#{id}"),
                    layout: lossy(r, 3)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// The return notices still `queued`, oldest first.
    pub fn queued_returns(&self) -> Result<Vec<QueuedReturn>, Error> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let rows = conn
            .prepare(
                "SELECT n.id, n.body, r.\"ref\", n.layout FROM notice n
                 JOIN return_notice r ON r.notice_id = n.id
                 WHERE n.state = 'queued' ORDER BY n.id",
            )?
            .query_map([], |r| {
                Ok(QueuedReturn {
                    id: r.get(0)?,
                    body: r.get(1)?,
                    reference: r.get(2)?,
                    layout: lossy(r, 3)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }
}

/// How many mail lines a morning list carries: threads awaiting a reply (kureha#101) and open
/// matters of mail that needs a reply (kureha#139).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MailLines {
    pub awaited: usize,
    pub replies: usize,
    /// Mails kureha could not read and so did not judge (kureha#150).
    pub unread: usize,
    /// Threads not judged yet because no model call is left for mail today (kureha#228).
    pub unjudged: usize,
}

/// A morning list to be queued ([`EventLog::queue_list`]).
pub(crate) struct List<'a> {
    pub sources: &'a [i64],
    pub mail: MailLines,
    pub forgets: Option<i64>,
    pub body: &'a str,
    pub layout: Option<&'a str>,
    /// The reminders it names, by id.
    pub reminders: Vec<i64>,
    /// How many events of the day it tells of (kureha#444).
    pub events: usize,
}

/// The day's cap of non-urgent notices: the day is `from` to `to` (the person's local day), and
/// `limit` of them may be queued in it. New-entry DMs are not counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayCap {
    pub from: Timestamp,
    pub to: Timestamp,
    pub limit: u32,
}

/// What dealing with a list slot did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Morning {
    /// The slot was dealt with before: nothing written.
    Done,
    /// A mail was forgotten, or a reminder changed, since the list's were read: nothing written, the
    /// slot stays open.
    Forgotten,
    /// Nothing was pending and not put off: nothing is sent.
    Empty,
    /// The day's cap was used up: nothing is sent, a `capped` event was written.
    Capped,
    /// The list was queued as notice `id`, event reference `reference`.
    Queued { id: i64, reference: String },
}

/// The start of the event reference of a notice the partner raised by itself (`bot/notice.rs`):
/// its `notice_queued` event counts towards the day's cap.
pub const PARTNER_NOTICE_REF: &str = "partner-notice@";

/// How many non-urgent notices (morning lists, returns of put-off entries and the partner's own
/// notices) were queued in the cap's day. A list of reminders alone is none (kureha#375).
pub fn non_urgent_count(conn: &Connection, cap: DayCap) -> Result<u32, Error> {
    let times: Vec<String> = conn
        .prepare(
            "SELECT created_at FROM notice
             WHERE id IN (SELECT notice_id FROM return_notice)
                OR (id IN (SELECT notice_id FROM list_slot WHERE notice_id IS NOT NULL)
                    AND id NOT IN (SELECT notice_id FROM reminder_listed WHERE alone = 1))",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let mut n = 0;
    for t in &times {
        let t = parse_time(t)?;
        if t >= cap.from && t < cap.to {
            n += 1;
        }
    }
    n += events(conn, Some(cap.from))?
        .iter()
        .filter(|e| e.kind == kind::NOTICE_QUEUED && e.reference.starts_with(PARTNER_NOTICE_REF))
        .filter(|e| e.at < cap.to)
        .count() as u32;
    Ok(n)
}

/// What a put-off press did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutOff {
    /// `n` entries come back at `review_at` (also when the same interaction made them before).
    Made { n: usize, review_at: Timestamp },
    /// No entry the notice names is still present: nothing was written.
    Gone,
    /// The source is [`away`]: nothing was written.
    Away,
}

/// A sent message whose put-off buttons no longer offer anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoneButtons {
    pub notice_id: i64,
    pub channel: u64,
    pub message_id: u64,
    /// The text it was sent with, which it keeps when it has no layout.
    pub body: String,
    /// Whether Discord took it laid out; `None` when it never had a layout.
    pub laid: Option<bool>,
    /// The stored layout, as it is.
    pub layout: Option<String>,
}

/// `notice_message.form` of a message Discord took laid out.
const LAID: &str = "laid";

/// What Discord took of a notice that has a layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Took {
    /// Laid out, or as its plain stand-in.
    pub laid: bool,
    /// Its words, for the page. `None` when they may not be kept: a warning of the checks quotes
    /// mail that no forget would find again (kureha#205).
    pub shown: Option<String>,
}

/// A notice that Discord took: what [`EventLog::notice_sent`] writes down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub id: i64,
    pub reference: String,
    pub detail: String,
    pub message: Option<(u64, u64)>,
    pub took: Option<Took>,
}

/// Writes down that Discord took a notice whose row is `queued`, or `from`: a mark that could not
/// be written at once is written over a stop that marked the row `dropped` since (kureha#359).
pub(crate) fn mark_sent(
    conn: &Connection,
    sent: &Sent,
    from: &str,
    now: Timestamp,
) -> Result<(), Error> {
    conn.execute(
        "UPDATE notice SET state = 'sent', sent_at = ?2 WHERE id = ?1 AND state IN ('queued', ?3)",
        params![sent.id, now.to_string(), from],
    )?;
    if let Some((channel, message_id)) = sent.message {
        // A notice sent twice (a kill before the mark) is the newer message.
        conn.execute(
            "INSERT OR REPLACE INTO notice_message
             (notice_id, channel, message_id, form, shown)
             SELECT ?1, ?2, ?3, ?4, CASE WHEN EXISTS (
                 SELECT 1 FROM notice WHERE id = ?1 AND body <> '') THEN ?5 END",
            params![
                sent.id,
                channel as i64,
                message_id as i64,
                sent.took
                    .as_ref()
                    .map(|t| if t.laid { LAID } else { "plain" }),
                sent.took.as_ref().and_then(|t| t.shown.as_deref()),
            ],
        )?;
    }
    append(conn, now, kind::NOTICE_SENT, &sent.reference, &sent.detail)
}

/// A stored text, of whatever type its value turns out to be: one that is no text must not fail
/// the read of the others.
pub(crate) fn lossy(r: &rusqlite::Row, at: usize) -> Result<Option<String>, rusqlite::Error> {
    use rusqlite::types::ValueRef;
    Ok(match r.get_ref(at)? {
        ValueRef::Null => None,
        ValueRef::Text(b) | ValueRef::Blob(b) => Some(String::from_utf8_lossy(b).into_owned()),
        _ => Some(String::new()),
    })
}

/// The stored layout of notice `id`, as it is; `None` when it has none.
pub fn notice_layout(conn: &Connection, id: i64) -> Result<Option<String>, Error> {
    Ok(conn.query_row(
        "SELECT layout FROM notice WHERE id = ?1",
        params![id],
        |r| lossy(r, 0),
    )?)
}

/// A return notice still to be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedReturn {
    pub id: i64,
    pub body: String,
    /// Its event reference, `promise-dm@<time>#<id>`.
    pub reference: String,
    /// The stored layout, as it is; `None` for a row of a kureha that wrote none.
    pub layout: Option<String>,
}

/// Whether notice `id` names any observation, that is, whether it carries the put-off buttons.
pub fn notice_has_entries(conn: &Connection, id: i64) -> Result<bool, Error> {
    Ok(notice_entries(conn, id)? > 0)
}

/// How many observations notice `id` names.
pub fn notice_entries(conn: &Connection, id: i64) -> Result<usize, Error> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM notice_entry WHERE notice_id = ?1",
        params![id],
        |r| r.get(0),
    )?;
    Ok(n.max(0) as usize)
}

/// The newest `deleted` row, 0 with none: it changes with every forget of a source row.
pub fn last_forget(conn: &Connection) -> Result<i64, Error> {
    Ok(conn.query_row("SELECT coalesce(max(id), 0) FROM deleted", [], |r| r.get(0))?)
}

/// Whether notice `id` is still to be sent: the outbox's sender asks right before Discord.
pub fn notice_queued(conn: &Connection, id: i64) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM notice WHERE id = ?1 AND state = 'queued')",
        params![id],
        |r| r.get(0),
    )?)
}

/// What the record of a refused layout says of the notice, beside its reference: notices queued
/// in one pass can share that.
pub(crate) fn refused_detail(id: i64) -> String {
    format!("notice={id}")
}

/// Whether the event record holds that Discord refused the layout of notice `id` at its send.
pub(crate) fn layout_refused(conn: &Connection, reference: &str, id: i64) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM event WHERE kind = ?1 AND \"ref\" = ?2 AND detail = ?3)",
        params![kind::LAYOUT_REFUSED, reference, refused_detail(id)],
        |r| r.get(0),
    )?)
}

/// Drops the still-queued notice `id`, one that is no returned entry's and no morning list's,
/// when it names entries and none of them is present any more,
/// so that it does not arrive as if they were new (kureha#395). A failure is never kept silent:
/// in the same transaction the line `line` makes of their count is queued as a notice with no
/// entries. Returns that notice's id, reference and text; `None` when `id` is to be sent.
pub(crate) fn drop_closed_notice(
    conn: &Connection,
    id: i64,
    reference: &str,
    now: Timestamp,
    line: impl FnOnce(usize) -> String,
) -> Result<Option<(i64, String, String)>, Error> {
    let tx = conn.unchecked_transaction()?;
    let (entries, open): (i64, bool) = tx.query_row(
        "SELECT count(*), coalesce(max(p.source_id IS NOT NULL), 0)
         FROM notice_entry ne
         JOIN observation o ON o.id = ne.observation_id
         LEFT JOIN present p ON p.source_id = o.source_id
         WHERE ne.notice_id = ?1
           AND ne.notice_id NOT IN (SELECT notice_id FROM return_notice)
           AND ne.notice_id NOT IN
               (SELECT notice_id FROM list_slot WHERE notice_id IS NOT NULL)",
        params![id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if entries == 0 || open {
        return Ok(None);
    }
    let dropped = tx.execute(
        "UPDATE notice SET state = 'dropped' WHERE id = ?1 AND state = 'queued'",
        params![id],
    )?;
    if dropped == 0 {
        return Ok(None);
    }
    append(
        &tx,
        now,
        kind::NOTICE_DROPPED,
        reference,
        "its entries are gone",
    )?;
    let body = line(entries as usize);
    tx.execute(
        "INSERT INTO notice (state, body, created_at) VALUES ('queued', ?1, ?2)",
        params![body, now.to_string()],
    )?;
    let new = tx.last_insert_rowid();
    let new_reference = notice_ref(now);
    append(
        &tx,
        now,
        kind::NOTICE_QUEUED,
        &new_reference,
        "entries gone",
    )?;
    tx.commit()?;
    Ok(Some((new, new_reference, body)))
}

/// Whether notice `id` still has its text: asked right before its message is edited, since a
/// forget may have emptied it after it was read.
pub fn notice_has_text(conn: &Connection, id: i64) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM notice WHERE id = ?1 AND body <> '')",
        params![id],
        |r| r.get(0),
    )?)
}

/// A notice still to be sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedNotice {
    pub id: i64,
    pub body: String,
    pub created_at: Timestamp,
}

/// The `queued` pending-list notices, oldest first. Return notices are left out: the bot's
/// promise loop alone sends those ([`EventLog::queued_returns`]); so are morning lists, which the
/// morning loop alone sends ([`EventLog::queued_morning`]); so are the partner's notices, which
/// the notice loop alone deals with (`bot/notice.rs`); so are the money-cap notices, which
/// `Bot::money_loop` alone sends (`bot/money.rs`); so is the DM that a run has no model, which
/// `Bot::no_model_loop` alone deals with (`bot/no_model.rs`); so are the send gate's offers, cancel buttons
/// and outcome notices, and its notices of checks not in use, which the gate alone makes again at
/// a start (`gate/gate.rs`): sent from here they would lose their buttons or go twice, and a
/// cancel button's `sent_at` starts a window; so is the DM that the answer buttons were turned off
/// by wrong PINs, which `Bot::pin_loop` alone sends (`bot/pin.rs`); so are the DMs of a reminder,
/// which `Bot::promise_loop` alone sends (`bot/remind.rs`); so are the DMs that look-ups are off, or
/// work again, which are judged anew at a start (`gate/desk_watch.rs`).
pub fn queued_notices(conn: &Connection) -> Result<Vec<QueuedNotice>, Error> {
    let mut stmt = conn.prepare(
        "SELECT id, body, created_at FROM notice WHERE state = 'queued'
         AND id NOT IN (SELECT CAST(substr(detail, instr(detail, 'notice=') + 7) AS INTEGER)
                        FROM event
                        WHERE kind IN ('send_offered', 'send_control', 'send_told', 'check_told',
                                       'desk_told'))
         AND id NOT IN (SELECT notice_id FROM return_notice)
         AND id NOT IN (SELECT notice_id FROM list_slot WHERE notice_id IS NOT NULL)
         AND id NOT IN (SELECT CAST(substr(\"ref\", instr(\"ref\", '#') + 1) AS INTEGER) FROM event
                        WHERE kind = 'notice_queued' AND \"ref\" LIKE 'partner-notice@%')
         AND id NOT IN (SELECT CAST(substr(\"ref\", instr(\"ref\", '#') + 1) AS INTEGER) FROM event
                        WHERE kind IN ('money_cap_told', 'no_model_told'))
         AND id NOT IN (SELECT notice_id FROM answer_pin WHERE notice_id IS NOT NULL)
         AND id NOT IN (SELECT notice_id FROM reminder_notice)
         ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, body, created_at) = row?;
        out.push(QueuedNotice {
            id,
            body,
            created_at: parse_time(&created_at)?,
        });
    }
    Ok(out)
}

/// The schema version a database has once opened.
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// One recorded observation of a pending entry, as first seen at this version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub source_id: i64,
    pub version: String,
    pub part: String,
    pub task_id: Option<String>,
    pub project: Option<String>,
    pub recommended_answer: Option<String>,
    pub stop_kind: Option<String>,
    /// When makiba asked, as derived from the entry's age at its first observation.
    pub asked_at: Option<Timestamp>,
    pub observed_at: Timestamp,
}

/// Where the database is: `$KUREHA_DB` when set, else `$XDG_STATE_HOME/kureha/kureha.db`, else
/// `$HOME/.local/state/kureha/kureha.db`.
pub fn db_path() -> Result<std::path::PathBuf, Error> {
    db_path_by(&|k| std::env::var_os(k).filter(|v| !v.is_empty()))
}

/// The same, from the settings `var` gives; one set to nothing is not given.
pub(crate) fn db_path_by(
    var: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<PathBuf, Error> {
    if let Some(p) = var("KUREHA_DB") {
        return Ok(PathBuf::from(p));
    }
    let state = match (var("XDG_STATE_HOME"), var("HOME")) {
        (Some(s), _) => PathBuf::from(s),
        (None, Some(h)) => PathBuf::from(h).join(".local/state"),
        (None, None) => {
            return Err(Error::Command(
                "neither KUREHA_DB, XDG_STATE_HOME nor HOME is set".into(),
            ));
        }
    };
    Ok(state.join("kureha/kureha.db"))
}

/// Opens (or creates) the database at `path` and brings its schema up to date.
pub fn open(path: &Path) -> Result<Connection, Error> {
    let mut conn = Connection::open(path)?;
    migrate(&mut conn)?;
    Ok(conn)
}

/// As [`open`], but creates nothing: `None` when there is no record of kureha's at `path`.
pub fn open_existing(path: &Path) -> Result<Option<Connection>, Error> {
    if !path.is_file() {
        return Ok(None);
    }
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE;
    let mut conn = Connection::open_with_flags(path, flags)?;
    let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version == 0 {
        return Ok(None);
    }
    migrate(&mut conn)?;
    Ok(Some(conn))
}

fn migrate(conn: &mut Connection) -> Result<(), Error> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if current > SCHEMA_VERSION {
        return Err(Error::Schema(current));
    }
    // A database with data in it gets a copy before its first pending migration; when the copy
    // cannot be written no migration runs. A new database (version 0) has nothing to lose.
    if current > 0
        && current < SCHEMA_VERSION
        && let Some(db) = conn.path().filter(|p| !p.is_empty()).map(PathBuf::from)
    {
        crate::backup::copy(conn, &crate::backup::before_path(&db, SCHEMA_VERSION)).map_err(
            |e| match e {
                Error::Backup(why) => Error::Backup(format!(
                    "could not back up the database before migrating it from schema version \
                     {current} to {SCHEMA_VERSION}, so no migration was run: {why}"
                )),
                other => other,
            },
        )?;
    }
    apply(conn, current, MIGRATIONS)
}

/// Runs those of `migrations`, the first ones of [`MIGRATIONS`], that come after version `current`.
fn apply(conn: &mut Connection, current: i64, migrations: &[&str]) -> Result<(), Error> {
    for (done, sql) in migrations.iter().enumerate() {
        let version = done as i64 + 1;
        if version <= current {
            continue;
        }
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        if version == ACCOUNTS_VERSION {
            add_account_columns(&tx)?;
        }
        if version == SOURCES_VERSION {
            add_source_columns(&tx)?;
        }
        if version == AUTOINCREMENT_VERSION {
            add_autoincrement(&tx)?;
        }
        if version == MAIL_CALLS_VERSION {
            add_mail_column(&tx)?;
        }
        if version == MESSAGE_KEY_VERSION {
            add_message_key(&tx)?;
        }
        if version == LAYOUT_VERSION {
            add_layout_columns(&tx)?;
        }
        if version == YES_NO_VERSION {
            add_yes_no_column(&tx)?;
        }
        if version == TELLING_VERSION {
            add_telling_columns(&tx)?;
        }
        if version == HANDOVER_ROW_VERSION {
            add_handover_row_state(&tx)?;
        }
        if version == WITHHELD_VERSION {
            add_withheld_column(&tx)?;
        }
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
    }
    Ok(())
}

/// Records each pending entry of one `makiba screen model` output once per version; returns
/// how many observations were new.
pub fn import(conn: &mut Connection, text: &str, observed_at: Timestamp) -> Result<usize, Error> {
    let entries = screen::parse(text)?;
    record(conn, &entries, observed_at)
}

/// Reads the screen for a command run by hand and records it as [`import`] does; returns its text
/// too. Nothing is recorded when the source is [`away`], or was turned off or back while the screen
/// was read: an older screen never goes over the first one the bot recorded.
pub fn import_read(
    conn: &mut Connection,
    read: impl FnOnce() -> Result<String, Error>,
) -> Result<(String, usize), Error> {
    let before = turn(conn)?;
    let text = read()?;
    let entries = screen::parse(&text)?;
    let added = record_since(conn, &entries, Timestamp::now(), before)?;
    Ok((text, added))
}

/// Records each entry once per (id, version); returns how many observations were new. While the
/// source is [`away`] it records nothing: only the bot's own read ends that.
pub fn record(
    conn: &mut Connection,
    entries: &[Pending],
    observed_at: Timestamp,
) -> Result<usize, Error> {
    let before = turn(conn)?;
    record_since(conn, entries, observed_at, before)
}

/// As [`record`], of a screen read when the newest turn was `before`.
fn record_since(
    conn: &mut Connection,
    entries: &[Pending],
    observed_at: Timestamp,
    before: Turn,
) -> Result<usize, Error> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if before.away || turn(&tx)? != before {
        return Ok(0);
    }
    let added = record_in(&tx, entries, observed_at, true)?.len();
    tx.commit()?;
    Ok(added)
}

/// Records one read of the bot in the caller's transaction; returns the ids of the new observations
/// and whether it is the first since the source was [`away`]. That one records every entry as new.
/// `now` is the bot's clock, by which a put-off entry is due.
fn record_read(
    tx: &Connection,
    entries: &[Pending],
    observed_at: Timestamp,
    now: Timestamp,
) -> Result<(Vec<i64>, bool), Error> {
    let back = away(tx)?;
    if back {
        let shown: Vec<i64> = entries.iter().map(|e| e.id).collect();
        show_anew(tx, &shown, now, observed_at)?;
    }
    // An entry told again waited while the person had the source off: that is no slow telling, so
    // its event does not say when it was asked.
    let new = record_in(tx, entries, observed_at, !back)?;
    if back {
        append(tx, observed_at, TURNED_BACK, "bot", "")?;
    }
    Ok((new, back))
}

/// How many observations [`record_and_queue_explained`] would add for these entries now, by the
/// same rule; nothing is kept. It waits for another writer, as that does.
pub fn would_record(
    conn: &mut Connection,
    entries: &[Pending],
    observed_at: Timestamp,
) -> Result<usize, Error> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (added, _) = record_read(&tx, entries, observed_at, observed_at)?;
    tx.rollback()?;
    Ok(added.len())
}

/// A notice queued with the observations it announces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queued {
    /// The `notice` row, when one was written (see [`record_and_queue`]).
    pub id: Option<i64>,
    pub body: String,
    /// The event reference of the notice.
    pub reference: String,
}

/// Records the entries as [`record`] does and, when any observation is new, queues the notice
/// announcing them in the same transaction: its `notice_queued` event and, when `durable`, its
/// `notice` row in state `queued` with a `notice_entry` row per new observation (what its
/// put-off buttons act on). `body` is given the number of new observations. Returns that number
/// and the queued notice, if any.
///
/// Only a caller that can later mark the row `sent` or `dropped` asks for `durable`.
pub fn record_and_queue(
    conn: &mut Connection,
    entries: &[Pending],
    observed_at: Timestamp,
    durable: bool,
    detail: impl FnOnce(usize) -> String,
    body: impl FnOnce(usize) -> String,
) -> Result<(usize, Option<Queued>), Error> {
    record_and_queue_laid(conn, entries, observed_at, durable, detail, |new| {
        NoticeBody {
            text: body(new.len()),
            ..NoticeBody::default()
        }
    })
}

/// What a notice about pending entries says, as it is to be stored.
#[derive(Debug, Default)]
pub struct NoticeBody {
    pub text: String,
    pub layout: Option<String>,
    /// The entries it offers the answer buttons on (kureha#9).
    pub cards: Vec<AnswerCard>,
}

/// `answer_card.drawn` of a card shown as it was sent, with its buttons.
pub const DRAWN_OPEN: &str = "open";

/// An entry with answer buttons, by the random name its buttons carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerCard {
    pub name: String,
    pub entry_id: i64,
    pub version: String,
    /// Whether they are yes and no, or only the one that asks for more explanation (kureha#276).
    pub yes_no: bool,
}

/// Writes the answer cards of notice `notice`, in the transaction that queues it.
fn add_cards(tx: &Connection, notice: i64, cards: &[AnswerCard]) -> Result<(), Error> {
    for card in cards {
        tx.execute(
            "INSERT INTO answer_card (account, name, notice_id, entry_id, version, drawn, yes_no)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                card.name,
                notice,
                card.entry_id,
                card.version,
                DRAWN_OPEN,
                card.yes_no
            ],
        )?;
    }
    Ok(())
}

/// What a new observation is of. Two of makiba's lists can share an id, so the id alone does not
/// tell which entry is new.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    pub id: i64,
    pub part: String,
    pub version: String,
}

impl Observed {
    pub fn is(&self, p: &Pending) -> bool {
        self.id == p.id && self.part == p.part && self.version == p.version
    }
}

/// As [`record_and_queue`], for a notice with a layout: `body` is given each new observation, the
/// same ones the notice names, and returns what is to be stored.
pub fn record_and_queue_laid(
    conn: &mut Connection,
    entries: &[Pending],
    observed_at: Timestamp,
    durable: bool,
    detail: impl FnOnce(usize) -> String,
    body: impl FnOnce(&[Observed]) -> NoticeBody,
) -> Result<(usize, Option<Queued>), Error> {
    let done = record_and_queue_explained(
        conn,
        entries,
        observed_at,
        observed_at,
        durable,
        detail,
        body,
        &[],
        |_| None,
        || true,
    )?;
    Ok(done.map_or((0, None), |done| (done.new, done.announced)))
}

/// What one read recorded, and the notices queued with it.
#[derive(Debug)]
pub struct Recorded {
    /// How many observations were new.
    pub new: usize,
    pub announced: Option<Queued>,
    /// One for each explanation that arrived.
    pub explained: Vec<Queued>,
    /// It was the first read recorded since the source was [`away`].
    pub back: bool,
}

/// As [`record_and_queue_laid`]; `held` are the entries of which makiba holds an explanation, and
/// when the request it answers was made. One that a press asked for, and that no notice brought yet, gets a
/// notice of its own from `explained`, whether its version is new or not. A new version of it is
/// then left out of the notice of `body`: the person gets the entry once (kureha#276). `now` is the
/// bot's clock, by which a put-off entry is due. `still` is asked last, with everything written: when
/// it says no, nothing is kept and the answer is `None` (kureha#487).
#[allow(clippy::too_many_arguments)]
pub fn record_and_queue_explained(
    conn: &mut Connection,
    entries: &[Pending],
    observed_at: Timestamp,
    now: Timestamp,
    durable: bool,
    detail: impl FnOnce(usize) -> String,
    body: impl FnOnce(&[Observed]) -> NoticeBody,
    held: &[(i64, Timestamp)],
    mut explained: impl FnMut(&Observed) -> Option<NoticeBody>,
    still: impl FnOnce() -> bool,
) -> Result<Option<Recorded>, Error> {
    // One that reads before it writes is refused at once while a DM is drawn again, and the screen
    // of this read may be the last that holds the explanation. This one waits.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (mut new, back) = record_read(&tx, entries, observed_at, now)?;
    let added = new.len();
    let mut arrived = Vec::new();
    for (entry, at) in held.iter().filter(|_| durable) {
        let asked = crate::bot::answer::asked_before(&tx, *entry, *at)?;
        if asked.is_empty() {
            continue;
        }
        let obs = tx.query_row(
            "SELECT observation_id FROM present WHERE source_id = ?1",
            [entry],
            |r| r.get(0),
        )?;
        if let Some(body) = explained(&observed(&tx, obs)?) {
            new.retain(|n| *n != obs);
            arrived.push((obs, asked, body));
        }
    }
    let announced = if new.is_empty() {
        None
    } else {
        let of = new.iter().map(|obs| observed(&tx, *obs));
        let body = body(&of.collect::<Result<Vec<_>, _>>()?);
        let detail = detail(new.len());
        let reference = notice_ref(observed_at);
        Some(queue(
            &tx,
            observed_at,
            reference,
            durable,
            &new,
            body,
            &detail,
        )?)
    };
    let mut queued = Vec::new();
    for (obs, asked, body) in arrived {
        let detail = format!("the explanation asked for by action(s) {asked:?}");
        let (seen, entry): (String, String) = tx.query_row(
            "SELECT observed_at, part || ':' || source_id FROM observation WHERE id = ?1",
            [obs],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let reference = explained_ref(parse_time(&seen)?, &entry);
        let q = queue(&tx, observed_at, reference, durable, &[obs], body, &detail)?;
        for action in asked {
            tx.execute(
                "INSERT INTO explained_notice (account, action_id, notice_id) VALUES (1, ?1, ?2)",
                params![action, q.id],
            )?;
        }
        queued.push(q);
    }
    if !still() {
        tx.rollback()?;
        return Ok(None);
    }
    tx.commit()?;
    Ok(Some(Recorded {
        new: added,
        announced,
        explained: queued,
        back,
    }))
}

fn observed(tx: &Connection, observation: i64) -> Result<Observed, Error> {
    Ok(tx.query_row(
        "SELECT source_id, part, version FROM observation WHERE id = ?1",
        [observation],
        |r| {
            Ok(Observed {
                id: r.get(0)?,
                part: r.get(1)?,
                version: r.get(2)?,
            })
        },
    )?)
}

/// Queues one notice that names the `observations`, in the caller's transaction.
fn queue(
    tx: &Connection,
    at: Timestamp,
    reference: String,
    durable: bool,
    observations: &[i64],
    body: NoticeBody,
    detail: &str,
) -> Result<Queued, Error> {
    let NoticeBody {
        text: body,
        layout,
        cards,
    } = body;
    let id = if durable {
        tx.execute(
            "INSERT INTO notice (state, body, created_at, layout)
             VALUES ('queued', ?1, ?2, ?3)",
            params![body, at.to_string(), layout],
        )?;
        let id = tx.last_insert_rowid();
        for obs in observations {
            tx.execute(
                "INSERT INTO notice_entry (notice_id, observation_id) VALUES (?1, ?2)",
                params![id, obs],
            )?;
        }
        add_cards(tx, id, &cards)?;
        Some(id)
    } else {
        None
    };
    append(tx, at, kind::NOTICE_QUEUED, &reference, detail)?;
    Ok(Queued {
        id,
        body,
        reference,
    })
}

/// The observations of one read, inside the caller's transaction; returns the ids of the new
/// ones. `prev_present` is still written for each new observation; since #36 nothing takes a
/// record back, so nothing reads it. `asked`: the event of a new one says when it was asked.
fn record_in(
    tx: &Connection,
    entries: &[Pending],
    observed_at: Timestamp,
    asked: bool,
) -> Result<Vec<i64>, Error> {
    let mut added = Vec::new();
    {
        let mut insert = tx.prepare(
            "INSERT INTO observation
             (source_id, version, part, task_id, project, recommended_answer, stop_kind,
              asked_at, observed_at, prev_present, appearance)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                     (SELECT COUNT(*) FROM observation WHERE source_id = ?1 AND version = ?2))",
        )?;
        // What the last good read showed: the entry's id, its observation and that one's version.
        let mut shown: std::collections::HashMap<i64, (i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT p.source_id, o.id, o.version FROM present p
                 JOIN observation o ON o.id = p.observation_id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
            rows.collect::<Result<_, _>>()?
        };
        let mut seen = std::collections::HashSet::new();
        for e in entries {
            seen.insert(e.id);
            let version = e.version.clone();
            if let Some((obs, _)) = shown.get(&e.id).filter(|(_, v)| *v == version) {
                // makiba's version follows the question, not the kept fields: a field makiba
                // changed under the same version is updated in the observation, which stays the
                // one observation (nothing new is recorded or announced).
                tx.execute(
                    "UPDATE observation SET task_id = ?2, project = ?3, recommended_answer = ?4,
                            stop_kind = ?5
                     WHERE id = ?1 AND (task_id IS NOT ?2 OR project IS NOT ?3
                                        OR recommended_answer IS NOT ?4 OR stop_kind IS NOT ?5)",
                    params![obs, e.task_id, e.project, e.recommended_answer, e.stop_kind],
                )?;
                continue;
            }
            // An observation recorded before makiba stated versions carries kureha's own
            // fingerprint of the entry. While the entry is still what that fingerprint says, it
            // is the same observation: it takes makiba's version, and nothing is recorded or
            // announced again. Its promises, notices and drafts name the row, which stays.
            if let Some((obs, old)) = shown.get(&e.id).cloned()
                && old == e.legacy_version()
            {
                let taken: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM observation WHERE source_id = ?1 AND version = ?2",
                    params![e.id, version],
                    |r| r.get(0),
                )?;
                if taken == 0 {
                    tx.execute(
                        "UPDATE observation SET version = ?2 WHERE id = ?1",
                        params![obs, version],
                    )?;
                    shown.insert(e.id, (obs, version));
                    continue;
                }
            }
            // An entry still present that goes back to a version it had is not a new
            // observation: only a return after `gone` is.
            if let Some(slot) = shown.get_mut(&e.id) {
                let earlier: Option<i64> = tx.query_row(
                    "SELECT MAX(id) FROM observation WHERE source_id = ?1 AND version = ?2",
                    params![e.id, version],
                    |r| r.get(0),
                )?;
                if let Some(obs) = earlier {
                    tx.execute(
                        "UPDATE present SET observation_id = ?2 WHERE source_id = ?1",
                        params![e.id, obs],
                    )?;
                    *slot = (obs, version);
                    continue;
                }
            }
            let asked_at = e.asked_at.map(|t| t.to_string());
            insert.execute(params![
                e.id,
                version,
                e.part,
                e.task_id,
                e.project,
                e.recommended_answer,
                e.stop_kind,
                asked_at,
                observed_at.to_string(),
                shown.get(&e.id).map(|(obs, _)| *obs),
            ])?;
            let obs = tx.last_insert_rowid();
            tx.execute(
                "INSERT OR REPLACE INTO present (source_id, observation_id) VALUES (?1, ?2)",
                params![e.id, obs],
            )?;
            shown.insert(e.id, (obs, version.clone()));
            append(
                tx,
                observed_at,
                kind::OBSERVATION_RECORDED,
                &format!("{}:{}", e.part, e.id),
                &match asked_at.as_ref().filter(|_| asked) {
                    Some(t) => format!("version {version} asked_at={t}"),
                    None => format!("version {version}"),
                },
            )?;
            added.push(obs);
        }
        // An entry the last read showed and this one does not is gone, once: it leaves `present`.
        let gone: Vec<(i64, String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT p.source_id, o.part, o.version FROM present p
                 JOIN observation o ON o.id = p.observation_id ORDER BY p.source_id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<Result<_, _>>()?
        };
        for (id, part, version) in gone.into_iter().filter(|(id, ..)| !seen.contains(id)) {
            tx.execute("DELETE FROM present WHERE source_id = ?1", params![id])?;
            append(
                tx,
                observed_at,
                kind::GONE,
                &format!("{part}:{id}"),
                &format!("version {version}"),
            )?;
        }
    }
    Ok(added)
}

/// Every observation, in the order it was recorded.
pub fn observations(conn: &Connection) -> Result<Vec<Observation>, Error> {
    let mut stmt = conn.prepare(
        "SELECT source_id, version, part, task_id, project, recommended_answer, stop_kind,
                asked_at, observed_at
         FROM observation ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            Observation {
                source_id: r.get(0)?,
                version: r.get(1)?,
                part: r.get(2)?,
                task_id: r.get(3)?,
                project: r.get(4)?,
                recommended_answer: r.get(5)?,
                stop_kind: r.get(6)?,
                asked_at: None,
                observed_at: Timestamp::UNIX_EPOCH,
            },
            r.get::<_, Option<String>>(7)?,
            r.get::<_, String>(8)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (mut o, asked_at, observed_at) = row?;
        o.asked_at = asked_at.as_deref().map(parse_time).transpose()?;
        o.observed_at = parse_time(&observed_at)?;
        out.push(o);
    }
    Ok(out)
}

/// The observation with row id `id`.
fn observation_by_id(conn: &Connection, id: i64) -> Result<Observation, Error> {
    let (mut o, asked_at, observed_at) = conn.query_row(
        "SELECT source_id, version, part, task_id, project, recommended_answer, stop_kind,
                asked_at, observed_at
         FROM observation WHERE id = ?1",
        params![id],
        |r| {
            Ok((
                Observation {
                    source_id: r.get(0)?,
                    version: r.get(1)?,
                    part: r.get(2)?,
                    task_id: r.get(3)?,
                    project: r.get(4)?,
                    recommended_answer: r.get(5)?,
                    stop_kind: r.get(6)?,
                    asked_at: None,
                    observed_at: Timestamp::UNIX_EPOCH,
                },
                r.get::<_, Option<String>>(7)?,
                r.get::<_, String>(8)?,
            ))
        },
    )?;
    o.asked_at = asked_at.as_deref().map(parse_time).transpose()?;
    o.observed_at = parse_time(&observed_at)?;
    Ok(o)
}

pub(crate) fn parse_time(s: &str) -> Result<Timestamp, Error> {
    s.parse()
        .map_err(|e: jiff::Error| Error::Command(format!("stored time {s:?}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The other writer ends only once this one waits for it, so one that does not wait fails.
    #[test]
    fn a_read_of_the_screen_waits_for_another_writer() {
        let name = format!("kureha-waits-{}.db", std::process::id());
        let path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_file(&path);
        let mut conn = open(&path).unwrap();
        let entry = Pending {
            part: "answer",
            id: 7,
            task_id: None,
            project: None,
            age_s: None,
            version: "v1".into(),
            asked_at: None,
            issue_at: None,
            recommended_answer: None,
            stop_kind: None,
            heading: None,
            issue: None,
            words: screen::Words::default(),
        };
        let entries = [entry];
        let write = |conn: &mut Connection| {
            let other = Connection::open(&path).unwrap();
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            let mut other = Some(other);
            conn.busy_handler(Some(move |_| other.take().is_some()))
                .unwrap();
        };
        let now = Timestamp::now();
        write(&mut conn);
        assert_eq!(would_record(&mut conn, &entries, now).unwrap(), 1);
        write(&mut conn);
        let body = |_: &[Observed]| NoticeBody {
            text: "x".into(),
            layout: None,
            cards: Vec::new(),
        };
        let detail = |_| String::new();
        let done = record_and_queue_laid(&mut conn, &entries, now, true, detail, body);
        assert_eq!(done.unwrap().0, 1);
        drop(conn);
        let _ = std::fs::remove_file(&path);
    }

    /// A new database gets every column whatever number their migration has; one that is in use does not.
    #[test]
    fn a_database_from_before_the_telling_of_ends_gets_its_columns() {
        const BEFORE: i64 = 32;
        const NEW: [&str; 4] = ["progress", "told_at", "passed_sum", "passed_month"];
        // The number is that of the last migration there was, so of the databases in use.
        assert!(MIGRATIONS[BEFORE as usize - 1].contains("decision_replaced_once"));
        assert!(MIGRATIONS[BEFORE as usize].is_empty());
        let path = std::env::temp_dir().join(format!("kureha-telling-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let conn = open(&path).unwrap();
            for column in NEW {
                conn.execute_batch(&format!("ALTER TABLE job DROP COLUMN {column};"))
                    .unwrap();
            }
            conn.pragma_update(None, "user_version", BEFORE).unwrap();
        }
        let conn = open(&path).unwrap();
        for column in NEW {
            let there: bool = conn
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM pragma_table_info('job') WHERE name = ?1)",
                    [column],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(there, "{column}");
        }
        drop(conn);
        std::fs::remove_file(&path).unwrap();
        let _ = std::fs::remove_file(crate::backup::before_path(&path, SCHEMA_VERSION));
    }

    /// A database in use, of the version before the mark of deleted rows (kureha#451), gets its column. The
    /// migration before it is named, as below.
    #[test]
    fn a_database_from_before_the_mark_of_deleted_rows_gets_its_column() {
        let path = std::env::temp_dir().join(format!("kureha-rows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        let db = path.join("kureha.db");
        let before = MIGRATIONS
            .iter()
            .position(|sql| sql.contains("TABLE IF NOT EXISTS talk_permission"))
            .unwrap()
            + 1;
        assert_eq!(before as i64 + 1, HANDOVER_ROW_VERSION);
        let mut old = Connection::open(&db).unwrap();
        apply(&mut old, 0, &MIGRATIONS[..before]).unwrap();
        let columns = "SELECT count(*) FROM pragma_table_info('handover') WHERE name = 'row_state'";
        let count = |conn: &Connection| conn.query_row(columns, [], |r| r.get::<_, i64>(0));
        assert_eq!(count(&old).unwrap(), 0);
        // An id that a proposal took again while its pass was under way, dated as that pass, and a row
        // whose time does not read: neither handover can be settled by the times.
        old.execute_batch(
            "INSERT INTO about_you (id, account, body, state, proposed_by, proposed_at, confirmed_at)
             VALUES (1, 1, 'x', 'confirmed', 'ai', '2026-12-01T00:00:00Z', '2026-12-03T00:00:00Z'),
                    (2, 1, 'y', 'confirmed', 'ai', '2026-12-01T00:00:00Z', 'unreadable');
             INSERT INTO handover (account, at, provider, model, source_table, source_id)
             VALUES (1, '2026-12-01T00:00:00Z', 'p', NULL, 'about_you', 1),
                    (1, '2026-12-05T00:00:00Z', 'p', NULL, 'about_you', 2);",
        )
        .unwrap();
        drop(old);
        let conn = open(&db).unwrap();
        assert_eq!(count(&conn).unwrap(), 1);
        for id in [1, 2] {
            let handed = crate::bot::forget::handed_of(&conn, 1, "about_you", &[id]).unwrap();
            assert_eq!(handed.len(), 1, "{id}");
            assert!(handed[0].uncertain, "{id}");
        }
        std::fs::remove_dir_all(&path).unwrap();
    }

    /// A database in use, of the version before the permission to talk outside (kureha#354), gets its table.
    /// The migration before it is named: when `main` brings another one, that one stays in front.
    #[test]
    fn a_database_from_before_the_talk_permission_gets_its_table() {
        let path = std::env::temp_dir().join(format!("kureha-talk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        let db = path.join("kureha.db");
        let own = MIGRATIONS
            .iter()
            .position(|sql| sql.contains("TABLE IF NOT EXISTS talk_permission"))
            .unwrap();
        assert_eq!(own as i64, TELLING_VERSION);
        let mut old = Connection::open(&db).unwrap();
        apply(&mut old, 0, &MIGRATIONS[..own]).unwrap();
        let tables = "SELECT count(*) FROM sqlite_master WHERE name = 'talk_permission'";
        let count = |conn: &Connection| conn.query_row(tables, [], |r| r.get::<_, i64>(0));
        assert_eq!(count(&old).unwrap(), 0);
        drop(old);
        assert_eq!(count(&open(&db).unwrap()).unwrap(), 1);
        let _ = std::fs::remove_dir_all(&path);
    }

    /// A database in use, of the version before pages could be held back (kureha#322), gets its column, also
    /// where an older version was put back beside it. The migration before it, of kureha#451, is named.
    #[test]
    fn a_database_from_before_pages_were_held_back_gets_its_column() {
        let path = std::env::temp_dir().join(format!("kureha-withheld-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        let db = path.join("kureha.db");
        let before = WITHHELD_VERSION as usize - 1;
        assert_eq!(before as i64, HANDOVER_ROW_VERSION);
        assert!(MIGRATIONS[before].is_empty());
        let mut old = Connection::open(&db).unwrap();
        apply(&mut old, 0, &MIGRATIONS[..before]).unwrap();
        let columns = "SELECT count(*) FROM pragma_table_info('job') WHERE name = 'withheld_at'";
        let count = |conn: &Connection| conn.query_row(columns, [], |r| r.get::<_, i64>(0));
        assert_eq!(count(&old).unwrap(), 0);
        drop(old);
        let now = open(&db).unwrap();
        assert_eq!(count(&now).unwrap(), 1);
        now.pragma_update(None, "user_version", before as i64)
            .unwrap();
        drop(now);
        assert_eq!(count(&open(&db).unwrap()).unwrap(), 1);
        let _ = std::fs::remove_dir_all(&path);
    }

    #[test]
    fn a_database_of_a_newer_schema_is_refused() {
        let path = std::env::temp_dir().join(format!("kureha-newer-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
                .unwrap();
        }
        let refused = matches!(open(&path), Err(Error::Schema(v)) if v == SCHEMA_VERSION + 1);
        let _ = std::fs::remove_file(&path);
        assert!(refused);
    }
}
