# Where an observation from a source other than makiba lives

Status: approved by the person on 2026-12-20 (Issue #123). The migration is the second slice of
#123 and is in `src/store.rs` (version 12); this note adds none.

Note on the migration as built: the `CREATE TABLE` is `IF NOT EXISTS`, and the added columns come
from `add_source_columns`, which skips a column that is there already, because tests put a database
back to an older version with later tables still in it.

Read `docs/design-concept.md` first: it treats a mail as an observation, keeps bodies "with an
expiry", and has "forget" delete the source observations.

## The question

The `observation` table holds makiba's pending entries. Its `source_id` is an `INTEGER`, its unique
key is `(source_id, version, appearance)`, `present` is keyed by that integer, and it has no source
column and no body. A mail (first source beyond makiba, from a Maildir folder) has a text id and a
body. Where does it live, and how do a matter, "forget" and body expiry reach it?

## The choice: option 3, one shared table for every source other than makiba

`observation` and `present` stay exactly as they are, makiba's alone. A new table,
`source_observation`, holds a mail, and later a calendar entry or a document. `matter` gets one
more column that names a row of it.

Why, against the other two:

- **Option 1 (one `observation` table with a source column)** rebuilds the table that every
  makiba reader joins (notice, put-off, promise firing, the morning list), changes the unique key
  and `present`, edits `tests/observation_unique.rs`, and makes every one of those readers
  carry a source filter. A filter missed in one place puts a mail into a makiba notice. It also
  leaves `part`, `task_id`, `project`, `recommended_answer`, `stop_kind`, `asked_at` as dead or
  `NOT NULL`-faked columns on every mail row.
- **Option 2 (one table per source)** keeps makiba's readers as they are, but `matter`, forget and
  expiry then have to name a row of any table (a source column plus code per table), and each
  new source repeats the migration, the forget code and the expiry code. This is the #93 stop:
  one table per source is what the person refused.
- **Option 3** keeps option 2's gain (no makiba reader can see a mail, by construction, with no
  filter to forget) and option 1's gain (one target for matter, forget and expiry), and the
  third source costs no migration.

## The exact shape

One new migration (the next version after the one #86 added; it is appended, so the account
column of #86 is written into the new table's own `CREATE`, not added by `add_account_columns`,
which runs only at its own version):

```sql
CREATE TABLE source_observation (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,  -- never reused: forget keeps rows naming it
    account         INTEGER NOT NULL DEFAULT 1,
    source          TEXT NOT NULL,          -- 'mail', 'calendar', later 'documents'
    source_ref      TEXT NOT NULL,          -- the source's own text id
    version         TEXT NOT NULL,          -- changes when the item changes
    body            TEXT NOT NULL,          -- '' once expired
    detail          TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(detail)),
                                            -- what only this source has (thread, from, start, end)
    observed_at     TEXT NOT NULL,
    body_expired_at TEXT,                   -- NULL while the body is kept
    UNIQUE (account, source, source_ref, version)
);
ALTER TABLE matter  ADD COLUMN source_observation_id INTEGER
    CHECK (source_observation_id IS NULL OR observation_id IS NULL);
ALTER TABLE deleted ADD COLUMN source     TEXT;
ALTER TABLE deleted ADD COLUMN source_ref TEXT;
ALTER TABLE deleted ADD COLUMN version    TEXT;
```

- A matter points at **either** a makiba entry (`observation_id`) **or** one source row
  (`source_observation_id`), never both. The `CHECK` is tested in `tests/source_observation.rs`.
- The migration moves no row: no existing row changes, `matter` and `deleted` hold none yet
  (nothing reads or writes them). The backup before a schema change is taken by `migrate` as it is
  today; no change there.
- The new table has no `present` list: a mail that leaves the folder is not told as "gone"
  (makiba's `gone` is about a pending question, which a mail is not). Revisit when a source needs it.

## How the three reach a mail

**Matter.** `matter.source_observation_id` names the row. A thread is several messages: `detail`
carries the thread key and the program chooses the rows of the thread to hand over, as the design
concept says. `draft.source_version` (text) is that row's `version`; the gate compares it with the
live row.

**Forget (#96).** One transaction, as `forget_before` does for utterances: for each
`source_observation` row to forget, write a `deleted` row (`source_table = 'source_observation'`,
`source_id` the integer row id, plus `source`, `source_ref`, `version`), delete the matters that
named the row and what hangs on them (drafts and approvals; the numbered `send` rows stay, they
are a record of what left), delete the row. `handover(source_table, source_id)` already names a row
by table and integer id, so the answer lists the providers from `handover` for those ids; the
handover rows are kept. The connector looks in `deleted` (`source`, `source_ref`) before it writes,
so a forgotten message is never read in again as new. Nothing is deleted if one step fails. The
`deleted` row's integer `source_id` of a makiba or utterance row is unchanged; the three new
columns are `NULL` there.

**Body expiry (#103).** The age is a setting with a default. A pass sets
`body = ''` and `body_expired_at = now` for rows with `body_expired_at IS NULL` and
`observed_at` older than the age; it reads the age at run time, so changing the setting applies to
old rows. The row stays, so its `UNIQUE` key still stops the message being read in as new; the
program never hands a row with `body_expired_at` set to a model. A matter or draft reaches the
fact by joining `matter.source_observation_id` (a draft through its matter) and reading
`body_expired_at`: it says "the mail it rested on has expired" instead of an empty text.

## The life of a `source_observation` row

- **Created** by a connector, only when `(account, source, source_ref, version)` is not in the
  table and `(source, source_ref, version)` is not in `deleted`.
- **A changed message** is a new row (new `version`); the old row stays until its own expiry.
- **Unchanged on a re-read**: no row (the unique key).
- **Withdrawn** in two ways only: its body expires (row stays, body empty), or forget deletes it
  (row gone, `deleted` row kept).
- **Created again** only after neither of those, never after forget.
- **Counted** by nothing yet. `connector_read` keeps the position and "last read at". Since
  kureha#139 a mail row is read by the needs-reply pass (`src/bot/needs_reply.rs`), which hands
  rows with a kept body that are not in `deleted` to the model, records each in `handover`, and
  may write a `needs_reply` matter naming the thread's newest row.
- **Leaves a reader's list**: an expired row leaves the list handed to a model and stays a
  marker; a forgotten row leaves everything.

## Every existing reader of `observation`, and what changes

All are in `src/store.rs` unless named. **None changes**: they read `observation`,
`present`, `promise`, `notice_entry`, which stay makiba's.

| Reader | What it does | Change |
| --- | --- | --- |
| `record` / `record_in` (writes `observation`, `present`) | one observation per (id, version) | none |
| `observations`, `observation_by_id`, struct `Observation` | read rows back | none |
| entries a notice names that are still present (join `present`) | put-off, return | none |
| put-off (`promise` insert) and promise firing (`present` lookups) | put off, return, gone | none |
| `present_ids` (used by `src/bot/morning.rs`) | the morning list | none |
| notice slot (`notice_entry` from `present`) | notice buttons | none |
| `src/bot/text.rs` (shows `source_id`), `src/bot/notify.rs`, `src/main.rs` | makiba entries | none |
| `src/proposal.rs`, `src/bot/notice.rs`, `src/bot/why.rs` | check observation ids the AI named | none |
| `src/bot/readiness.rs`, `src/week.rs` | read events only | none |

## Every existing test file the migration edits

- `tests/schema.rs`: the old-database test drops `account` from every table it finds
  (`ALTER TABLE ... DROP COLUMN account`). `source_observation` has `account` in its unique key,
  so that drop fails. Edit (done): `DROP TABLE source_observation;` after the `NEW_TABLES` loop.
  The added `matter` and `deleted` columns go with those tables, which that test drops too.
- `tests/observation_unique.rs`, `tests/backup.rs`, `tests/not_yet.rs`, `tests/observe.rs` and
  the rest: **no edit**, because `observation` and `present` do not change. (Under option 1 the
  first would be edited: its duplicate-row insert and old-schema copy name the unique key.)

## What `detail` holds for a mail (kureha#101)

The connector writes these keys from the message's header block when it reads the message, so what
is awaited is worked out from `detail` alone and an expired body changes nothing. A key the
message does not give is left out.

| key | value |
| --- | --- |
| `thread` | the first id of `References`, else the `In-Reply-To` id, else the message's own `Message-ID`; no angle brackets, lower case |
| `from` | the address of the first `From` mailbox, lower case |
| `date` | the `Date` header as RFC 3339 UTC |
| `message_id` | the `Message-ID`, as `thread` is written |
| `subject` | the `Subject` as text (kureha#134): encoded words (`=?charset?B?...?=` or `?Q?`) decoded, control characters made blanks, at most 200 characters. Left out when the message gives none, or when a word is in a charset other than UTF-8, US-ASCII or ISO-8859-1 |

An awaited line names the mail by the `subject` of the thread's newest message from the person (a
leading `Re:`, `Fwd:` or `Fw:` removed) and, after it, the address (`from`) of the thread's newest
message from anyone else, where there is one; where no subject is stored it shows the thread key. The
subject is shown as text only (characters Discord reads as formatting, a link or a mention get a
backslash before them; a bare address such as `https://example.com` is left as written, which
Discord may draw as a link) and is not handed to a model.

A row stored before this has `detail` `{}`: it is not judged, and a later read of the same message
fills its `detail` (nothing else of the row changes). A row whose `detail` lacks `subject` is given
that key alone by a later read of its message. Neither gets a subject with a hidden or
direction-changing character (kureha#290): the row's version stays the same, so an approval given
while it had no subject would hold beside one the person never saw. Such a row stays without a
subject. A thread is awaited when its newest message
(by `date`) is from one of the person's own addresses (`KUREHA_MAIL_SELF`) and is at least
`KUREHA_AWAITED_DAYS` (default 3) days old; a newer message from anyone else answers it. The list
is made by the program at each morning-list time; no model decides it and no body is read.

Mail older than the window (`KUREHA_MAIL_WINDOW_DAYS`, default 30 days, counted on the message's
`date`) is not stored when it is first read (kureha#232); a message without a readable `date` is
stored. A thread whose newest message is older than the window is not listed as awaited. A row
already in the record is not deleted for its age.

## What a second and a third source add

A calendar (kureha#444): `source = 'calendar'`, `source_ref` a hash of the calendar's id and the
event's, `version` a hash of its content, `body` the notes alone, `detail` the title, place, start and
end, so that an event is still listed once its body expired. Documents: `source =
'documents'`, `source_ref` the file id, `version` the revision, `body` the text. Each adds a
connector module, its `connector_read` row and its own `detail` shape. **No migration**, no change
to matter, forget or expiry: they act on `source_observation` as a whole.

## Which Issue carries the migration

**#123 itself**, as its second slice (the migration and its test, nothing else). #93, #96 and #103
all need the table, #93 is a narrow module task, and the reason #86 was one migration was that
landings collided on `MIGRATIONS`; one owner avoids a repeat.

Changed lines of #93's definition of done:

- "(source, source id, version)" becomes "rows of `source_observation` (source `mail`, `source_ref`
  the Maildir file's stable name without its flags, `version` a hash of the file's content)".
- "Shared files: ... It does not append to `MIGRATIONS` in `src/store.rs`, unless the design of #123
  names this Issue as the one that carries the migration" becomes "... It does not append to
  `MIGRATIONS`: `source_observation` comes from #123's migration, which lands first. If a table or
  column is missing beyond it, report blocked."
- "Depends on #86 #123" stays, and #123 means its migration slice, not this design.
- Add: "A message in `deleted` is not read in again."

#96 and #103 keep their text; the table they need is there from #123's migration.

## Limits

- No `present`/gone tracking for sources other than makiba.
- A body is one text; attachments are not read.
- Whether an approval row is deleted by forget or kept is for #96 to confirm with the person; this
  note proposes deleting it with its draft.
