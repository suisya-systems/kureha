# kureha

## The design concept

- Read `docs/design-concept.md` before a design, or a review, of anything beyond the current phase.
  It is the target kureha is meant to reach, not a description of what is built. Check a proposal
  against it first: it may already hold what the proposal adds.
- kureha is the go-between. Do not build a change that would put into it work that takes long or
  needs outside tools, an outside tool, or a wider network: report it, and ask an outside system for
  the work (`docs/design-concept.md`, "Decided", 2026-12-25).

## The trust list

`.github/trust-paths` names the files that guard what only the person may decide: sending and who it
goes to, approvals and their pages, the answers to makiba and the PIN, keys and settings, what shuts
in the model's child process, the stop, the tables of the record, and the tests of these. makiba puts
a design that touches a listed file, and an edit of a listed test, before the person; what the list
does not name may land without them. So a change that adds a file that guards one of these, or moves
such a guard to another file, adds that file to the list, and one that removes or renames a listed
file corrects its line. A file under `.github/` lands by the person's own hand, in a change of its
own when the work is test-first.

`.github/design-hold` is a shorter list in the same form: the core of these guards. makiba is to hold
a task that changes a file it names until the person has approved the task's design; a project with no
such list is held by its whole trust list. A change that moves, renames or removes a file named there
corrects its line there too.

A file of `src/` that starts a program or a model child of its own, or connects in a way
`tests/sender.rs` does not look for, is on the trust list (kureha#312): `tests/trust_paths.rs` looks
for the words of its `OUTSIDE` in every other file. Put one that kureha itself needs in a listed file,
such as one under `src/gate/`; a new single file elsewhere cannot be listed before it exists.

## The check of a finished file (kureha#362)

- `docs/release.md` is the design of the prebuilt executables. `scripts/release-check.sh` starts a
  finished file once before it is released, and `tests/release_check.rs` runs it on the program built
  there. It connects to nothing outside the machine because a money cap that is no amount ends the
  start: `bot::start` reads the caps after the isolation and the network bound are proven, and before
  the connection to Discord. Keep that order.
- It knows kureha by its words: the start of `CANNOT_ISOLATE` in both `isolate` modules, the end of
  that and of `CANNOT_BOUND`, the start of the line `kureha bot` says once the network bound held
  (`src/main.rs`), the line of a start with no model, and doctor's `ok   KUREHA_MODEL:`. A change of
  one of these changes the script with it.
- `kureha --version` takes the release's name from `RELEASED_AS` when it is built. Only the release
  workflow sets it, and not for the tests.
- `scripts/release-pack.sh` makes the archive (kureha#458). It stops at a library with no licence file
  at the top of its source: a new dependency without one fails `tests/release_pack.rs`.
  `scripts/apparmor-kureha` allows user namespaces for one person's `~/.local/bin/kureha` alone, whose
  home folder is written in it before it is loaded; do not widen it without the person.

## What kureha reads from makiba

- Knowledge of makiba belongs in `src/makiba/`. Other files of `src/` still name it;
  `tests/makiba_in_one_place.rs` holds that list, with the number of lines of each, comment lines
  left out. Put new knowledge of makiba in `src/makiba/`, not in the list. When a change takes some
  out, the test fails until the list has the lower number.
- In it `screen.rs` runs `makiba screen model` and reads its format into kureha's own types
  (`src/screen.rs`), `requests.rs` reads that output's list of the person's requests and has the words of
  the DMs about them, `answer.rs` builds the answer command and `keys.rs` finds the key files. What they
  use and is not makiba's is in `src/gate/`: `deadline_run.rs` runs a command to its deadline,
  `path_walk.rs` follows a path through its links. Neither may name makiba.
- makiba is optional, as mail is (kureha#360). `src/makiba/` decides once, at the start, whether it is
  connected: not with `KUREHA_MAKIBA=off`; with `on` or any other value, a record that shows a good
  read, or the program on `PATH`. Not connected is not unreadable: nothing reads it and nothing is told of it. Connected and
  unreadable is told. A new reader of makiba asks `Bot::has_makiba` first and reads through
  `Bot::read_screen`, which marks the first good read in `connector_read` (a row with no time, so it
  is never stale).
- Turned off (kureha#411): a start with `KUREHA_MAKIBA=off` writes the event `makiba_off` and drops the
  queued DMs about makiba's entries; the bot's first recorded read after it writes `makiba_back`, in
  the transaction that ends the put-offs that came due and records every entry that still waits as new.
  Between the two events `store::away` is true, also in a later run that has makiba connected but no
  good read yet: `present` and the promises are old. Code that tells, lists, returns, puts off, shows
  or answers an entry from the record asks `store::away` in the transaction or read it acts on.
  Only the bot's own read ends it: a read by hand records no entry meanwhile.
- kureha reads makiba only through `makiba screen model`, never makiba's database or files. At the
  start it opens makiba's key files for the isolation's proof, and reads nothing of them (below).
  The two other commands it runs are `makiba answer` ("The answer buttons") and `makiba request` ("New
  work the person asks for"), each for a press of the person; of the second it also reads the `--help`,
  at the start and in `kureha doctor`, once `KUREHA_MAKIBA_REQUESTS` is set.
- The output is `{"interface": N, "model": {...}}`. kureha reads interface 3 only and refuses any other
  (interface 2 included), and an output with no `"model"` part, saying which it got and which it
  reads (`src/error.rs`).
- Where the fields kureha uses sit (`src/makiba/screen.rs`):
  - `interface`: at the top level, beside `model`.
  - `model.answers.entries[]`: the pending questions (`id`, `version`, `asked_at`, `task_id`,
    `project`, `age_s`, `recommended_answer`, `stop_kind`, `heading`, `issue`). `version` and
    `asked_at` are makiba's: an entry without a text `version` is not read, and nothing is
    computed in its place. makiba's `version` follows the question; a changed `task_id`,
    `project`, `recommended_answer` or `stop_kind` under the same version is updated in the
    recorded observation, which is not a new one. `heading` is the kind and the question
    in the person's words, one line; kureha shows it, trimmed, with the recommended answer on the
    entry's DM line, and an entry without one (or with a non-text one) keeps the line without it.
    `issue` is an object (`number`, `repo`, ...); kureha's ref is `<project>#<number>`, and
    `(repo, number)` is what `blocked_by` names the entry by.
    The DM's layout also shows `question`, `if_yes`, `if_no`, `recommend`, `why` and
    `background`, each from the entry's `plain` (the person's language) where that is an object
    with a text `question`, else from the entry itself (as it was asked). Beside `plain`, the
    entry's own `background` is the question and background as asked. Of merges it shows `card`
    (`ask_words`, `title`, `if_yes_words`, `if_no_words`, `gate_words`, `warnings_words`), of hand
    merges `row.title`, `if_yes_words` and `if_no_words`. All are read leniently.
    Of an answer entry's explanation it reads `lines.explain` (makiba takes a request for one),
    `explain.asked.at`, `explain.explained.text` and `explain.waiting`. While `waiting` is not
    `false`, the one makiba holds is older than its newest request and is not used.
  - `model.merges[]` and `model.hand_merges[]`: pending merges (`id`, `version`, `asked_at`,
    `task_id`, `project`, `age_s`). `hand_merges` is sent only when it has something to say, so it
    can be absent. They state no issue, so what they unblock is not known.
  - `model.ready.not_ready[]`: work that cannot start yet (`ref`, `kind`, `blocked_by`).
    `blocked_by` is `[{repo, issue, open, alone}]`: *affects* counts the rows with an open
    blocker naming the entry, *alone makes startable* those where makiba states `alone: true`
    (not recomputed). A `blocked_by` that is null or not in that shape (the scan did not read it)
    makes every count not known, never 0. `ready.held` and `ready.unranked` are not read.
- Fixtures under `tests/fixtures/` are captures of that output, never a shape written from
  memory: each carries a `_captured` line (makiba version, date), and `tests/screen_shape.rs`
  refuses a fixture without it, or without the `model` wrapper. `screen_model_real.json` comes
  from `makiba screen model --sample` through `scripts/capture-screen-model.sh --stdin`
  (a worker can run makiba only for the sample); `screen_model_cards.json` is the same of a newer
  makiba, cut to four lists. A fixture whose values had to be set by hand
  keeps the real shape and says so in its capture line.
- No name, path or host of anyone's machine goes into a fixture.

## The week's numbers

- `kureha week [--json] [--until <time>]` prints the seven days up to now, in the person's
  language; it calls no model. The rest of this item is makiba's part, from the `event` table
  alone (`src/week.rs`). Asked time is the `asked_at=` of an
  `observation_recorded` event; told is the first `notice_sent` of the notice queued at the same
  time; gone is the first `gone` after the entry's latest observation. The time the source was
  unreadable is from `source_unreadable` to the next `source_readable`, which the bot writes only
  when the state changes, or to `source_off`, which a start with makiba not connected writes when
  such a time is still open.
- The rest is `src/bot/track.rs` (approvals per kind) and `src/bot/weekly.rs` (kureha#234), counts
  only, nothing of a mail:
  - Drafts whose DM Discord first accepted in the week (`approval_offer_sent`), each in one of:
    approved as it was, approved after an edit, dismissed, left. A forgotten draft is in none.
  - Missed (`needs_reply::missed`): threads the person answered in the week with no `needs_reply`
    matter, made by the time of the answer, for a mail of others since their previous mail in it.
    Not known (JSON `null`) with no `KUREHA_MAIL_SELF`, or no mail of the person's in the record.
    An answer from before mail was first read (`mail_first_read`, written once by
    `mail::read_all`, also for an empty folder) is not counted.
  - Unused days: of the seven calendar days (`KUREHA_TIME_ZONE`) up to the week's end, those with
    no `person_act` event. `weekly.rs` alone writes it, with no detail: ref `message` or `button`
    for each event of the person's own DM (`Bot::handle`), `page` for each page answered. A new page
    calls `weekly::page_answered` too. A day before the acts were recorded (`person_act_recorded`,
    written once at a start) is not counted; that day itself and a day still running count only
    once something was done.
  - With makiba not connected its lines are left out, unless the week holds something of it. With
    mail not connected the lines of drafts and missed mail are left out, unless a draft was shown in
    the week or the record holds a mail. The JSON keeps every key (kureha#413).
  - `KUREHA_MAIL_SELF`, `KUREHA_TIME_ZONE`, `KUREHA_MAKIBA` and `KUREHA_MAIL_DIR`, where the shell
    does not set them, are read from
    the settings file of the service. One set to nothing in the shell stays so.

## How a DM is laid out

- The DM of new pending entries is laid out in Discord's message components (`src/bot/layout.rs`,
  kureha#271): a frame per new entry (at most 3, in rank order), the others in short form. The
  question with all its lines, the recommendation, and what yes and no lead to stand outside the
  fold; the background is in a closed fold. What is cut or left out says so. An id that two of
  makiba's lists share gets no frame.
- Words from outside go through `Outside`, which escapes them; every other word is an entry of the
  text table (`laid_*`). The module alone builds the JSON and measures it against Discord's limits.
- `folds` is the one place that knows how something is folded, `button_style` the one that gives
  a button its colour.
- `notice.layout` holds the DM's data as JSON with a version, so a replay and an edit are laid out
  too; one that does not read is replaced by fixed words, never by `notice.body`. `forget` empties
  it with `body`.
- A list of pending entries (new, explanation, returned, morning) is also held to 10,000 bytes of
  its `components` JSON (kureha#395; Discord documents no byte limit). The bound only shrinks: it
  cuts folds, rows and extra frames, never the last frame; where even that does not fit, Discord's
  documented limits alone apply.
- A layout Discord refuses (status 400 or 413, code 40005, or "Message size exceeds maximum
  allowed") goes out once as a plain stand-in from the same data, back through the queue, so the
  stop, the gate and the row are asked again; `layout_refused` is written, the stand-in of a notice
  waits until it is, and a replay does not send that layout again.
- A queued DM of new entries whose entries are all gone is not sent: it is dropped, and one line
  saying so is queued in the same write (`store::drop_closed_notice`).
- `notice_message.form` keeps how Discord took the message, since a laid-out one can never
  be edited to plain text; `notice_message.shown` keeps its words for the page.
- Drafts, the gate's offers, warnings and outcomes, refusals to draft and the partner's notices are
  each a `Sheet` (`src/bot/layout/sheet.rs`, kureha#274): one frame whose first line says the state
  in words, its colour taken from that line's mark. Plain text and frame are made from the same
  table entry (`text::fixed`, `Sentence`).
- A draft's DM has the approve button only when its plain text and its frame both show subject,
  recipients and body whole, with no hidden or direction character; one predicate
  (`approval::dm_text`) decides for both.
- Which characters are hidden is decided by `hidden_in` (`src/bot/layout/sheet.rs`) alone, for the
  DM and the approval page. The page draws each as a mark with its code. `approval::approve` holds
  the rule for every way of asking (kureha#281): with one in the subject, the recipients or the
  body, only a form that says it showed the marks (field `marked`) approves, and only when each is
  on the list `may_stay` (joiners and variant selectors). Any other is approved nowhere. An edited
  body with one is drawn again with its marks first, and approved when it is sent back unchanged.
  While the page's text field holds one that is approved nowhere, its form has a button (`take_out`,
  kureha#291) that takes all of those out of what the person has in the field and shows the rest
  there again; it never reaches `approve` and changes no approval and no draft (the answer is
  counted as an act of the person, as every page is).
- What a check found stands in a text of its own, and is kept nowhere: the gate stores no layout,
  and only a sheet with `page` (the partner's) has its words kept in `notice_message.shown`.
  `notice.layout` holds a refusal to draft and a partner's notice (`sheet::Kept`), told apart from
  the pending list's by its shape.
- The answer to a deferred press goes through `Inner::answer`: an edit of the deferred answer
  (`Discord::answer_deferred`), and once more as plain text when Discord refuses its layout.
- The morning list and the return of a put-off entry are laid out too (`src/bot/layout_morning.rs`,
  kureha#273), by the same way out. The list has a frame for the open reminders (kureha#375), one for
  the pending entries, with what yes and no lead to in a closed fold each, and one for the mail
  sections; the heading, the first row and the "more" line of the reminders and of every mail section
  are set aside before the entries get their room. A returned
  entry stands in the frame of a new one, in makiba's words from the last screen read in this run.
  Its stored layout says which version it shows and whether the words are makiba's
  (`own.Returned`); with no such words the frame says why and shows the record alone.
- A `Discord` without layouts (the tests' stand-ins) gets the plain text of `notify::message`,
  `notify::morning_message` or `returned_text`.
- What kureha says itself (`src/bot/layout/said.rs`, kureha#275) is one frame: the notices, the
  replies to stop and resume, the "working" note and the page links. Its first line says the state
  in words with a mark of the frame's colour (`say_*` in the text table). An error text and a
  refused host stand in a code block they cannot leave. The older plain text of each stays in the
  record and is what a `Discord` without layouts gets.
- A frame means kureha's own word. So an answer of the model has none, a link in it that hides its
  address is written out (`links_written_out`; the record keeps the answer as it was), and plain
  messages go with Discord's link previews off, since a preview is a frame made of a stranger's
  words.
- A reply past the queue (`answer_past_stop` in `src/bot/mod.rs`: stop, resume, a closed gate, the
  page word) gives a layout 3 seconds; refused, failed or not answered for, the same words go at
  once as plain text. Discord may have taken the first, so such a reply can come twice. The edits
  of the "working" notes run beside a stop's reply and never hold it back.
- These replies go in the order in which what they say was decided (`src/bot/replies.rs`), so a
  late "stopped" never follows "resumed", nor a dead link the one that opens. A reply waits 5
  seconds for those before it; behind the reply to a stop button it waits until 11 seconds after
  that stop, when that is later.
- A stop and a resume go by the ids that Discord gives their messages and presses, whose upper bits are
  the time (`Stops::all_before`). A stop always closes the gate. A resume first waits for the stops taken
  in before it, and opens the gate only when its id is more than a second later than that of every stop,
  and no stop was taken in since; else its reply says how the gate stands. That comparison, under
  `gate_op`, is the decision: a stop taken in after it closes the gate once the resume frees the lock.
  The gate may be open for that short time, but what a stop holds back is held from the stop's arrival.
  A start with a closed gate counts as a stop of that moment. A message goes in through
  `Bot::handle_message`, with its id. A stop's arrival waits for none of this.
- A new session with Discord (`ready`, not `resume`) brings nothing that was sent before it, so
  `Bot::new_session` reads the DM back (`stop::look_back`), page by page, to the newest stop word of the
  person's or 1,000 messages. At an open gate that word is carried out, unless a resume word is more than a
  second later: one in the DM that was never edited, or one taken in (`Stops::resumed`). At a closed gate
  only its time is noted, so that an older resume still on its way opens nothing, and for that the
  reading goes on past a resume word. It is decided under `gate_op`, before the stop is counted. Nothing that
  is read back opens the gate, and no other text of it goes to a log, the record or the model. A newer session
  ends an older look, but never a stop it began. A stop word that is read back and arrives too is one stop,
  by its id (`Stops::read_back`). The look itself tells the person, once and past the outbox,
  that the DM cannot be read.
- What a stop holds is held by its id too: an act with an id from before the resume that opened the gate
  last was sent before a stop or while stopped, and has no counts, as at a closed gate
  (`Stops::unless_late`, `tests/act_ids.rs`). So whatever counts the stops for a message, a press or a
  form as it arrives passes the count through it, with the act's id. A resume at an open gate divides
  nothing.
- A stop button closes the gate and ends the model's processes without waiting for Discord
  (`src/bot/stop.rs`). Its acknowledgement goes beside them, with a 3 second limit. When it is
  refused or not answered for, the reply goes to the DM; only a press whose acknowledgement ran out
  of time is also answered, after the DM, with one followup that no other reply waits for.
- The "working" note keeps the form Discord took it in, so that the edit that takes its stop button
  off is one Discord accepts; a refused edit is made once more in its smallest form.

## The answer buttons (kureha#9)

- With `KUREHA_ANSWER_BUTTONS=on` the frame of a new or a returned entry carries yes and no buttons.
  A press runs `makiba answer <id> <yes|no> --shown <version>` as the person. `src/bot/answer.rs`
  alone writes `person_action`, and makes and starts the call, from a button event;
  `src/makiba/answer.rs` alone builds the command from it. A test scans `src/` for this; it does not
  see a call that `src/makiba/answer.rs` itself would start, so none may be started there.
- Which entries: `screen::offers`, on makiba's raw lists (an entry `screen::read` drops can still
  share an id), and `Layout::offer` (a frame of its own; the question and the yes and no lines
  whole; a heading that says more than the question does not stand for it). A `stop_line` it does not know, or a field that is missing, means no buttons. Both
  conditions of the entry are asked again at the press. None without `Bot::protected_person_key`.
- A button names its card by a random name (`answer_card`), never by a row number or an entry id:
  after a database is replaced an old button must find nothing.
- `pressed` -> `calling` -> a last state. The step to `calling` and the start of the command are
  under `gate_op`, after the live gate and the count of stops are compared with those at the press.
  `calling` is never tried again: after a crash or 60 s it is `unknown`. Only `not_sent` (makiba was
  not called) gives the buttons back. A last state that cannot be written is tried until it is, and
  no press is taken before what an earlier run left was ended (`Inner::answers_ended`). A press that
  arrives while the gate is closed is refused, also when a resume comes before Discord
  took its acknowledgement. A stop counts from its arrival (`stop::start`), not from when Discord
  takes its acknowledgement or the gate closes. It is too late once `answer::start_unless_stopped`
  has started makiba; the DM then says what became of the answer. The process's own
  shutdown counts as a stop that is never over, since a resume can open the gate meanwhile.
- What became of a press is said whether or not buttons may be shown now, also `not_sent`, and also
  once the entry is gone. A DM shows the buttons only in a run that can use them: the end `:off` of
  `answer_card.drawn` (`answer::drawn_now`) has it drawn again, once, when that changes and
  one of its entries still waits. These edits are made beside the reads and the presses
  (`answer::draw_others`): a read waits 5 s for them at most, and a press for one at a time.
- A card's state is that of the latest press on its entry and version, on whichever card. The
  message is drawn from it by `answer::draw` alone, one edit at a time; `answer_card.drawn` says
  what Discord last took, so an edit that failed is made again after the next read.
- A returned entry is offered buttons from the same screen read as its words (`View::offers`), and
  not when `answer::may_press` says that a press on it stands; the outbox asks that again just
  before any DM with cards is sent (`answer::before_send`). It is on two DMs then, so a press draws
  every DM that is behind, not its own alone. The morning list has no answer buttons.
- `answer::before_send` also gives the cards new names for each send: Discord may have taken an
  earlier one that kureha does not know of and never edits, so its buttons must find nothing. For
  the same reason a press counts only on a DM that `answer::message` finds: `sent`, laid out, with a
  known message, not emptied by a forget.
- A DM names buttons only where it has some, and else the command (`Layout::how_to_answer`).

## The button for more explanation (kureha#276)

- It stands on each open frame of an entry with `lines.explain` while the answer buttons are on, also
  on one without yes and no: `answer_card.yes_no` is 0 there, and `answer::open_card` takes no yes or
  no on such a card. It answers nothing, so it asks for no PIN; the lock turns it off all the same.
- A press is a `person_action` with the answer `explain`, and goes the way of yes and no
  (`answer::Asks`). It is allowed once for an entry and version, beside a yes or no: each has an index
  of its own, and every question about one of them (`may_press`, `DRAWN`, `asking_sql`) leaves the other
  out. Only a request that found the question changed takes the yes and no off its card.
- `store::record_and_queue_explained` queues the DM with the explanation in the write of the read
  that found it, and `explained_notice` names the requests it answers, so it comes once, also across a
  restart. The entry is then left out of the DM of new entries. A notice that was dropped (a stop)
  answers none: the next read queues another.
- The explanation's fold is open from the start and has its label alone, since the person asked for
  the text; every other fold of a card is closed (`Folded::open`).
- An explanation belongs to a press when makiba states a request made at the press or later: one that
  never reached makiba matches nothing.
- That notice has a reference of its own (`store::explained_ref`), so `store::Told` can say by which
  of a read's notices an entry was told.
- From the moment the new DM is sent, a press on an older DM of the entry is refused by the record
  (`answer::REPLACED`); the next read takes its buttons off.

## The PIN for an answer (kureha#277)

- `screen::PIN_STOPS` names the stops whose entries ask for the PIN. A null `stop_line` and those of
  `screen::BUTTON_STOPS` take one press; any other one has no buttons. An entry that asks for the PIN
  must also hold no unknown field, say in `plain` what it says itself, and be drawn whole and just
  as written (`Card::shows_all`, `layout::drawn_as_written`). `transfer` and `read_path` are on the
  list from their words alone, with no capture yet. Add another line only with a capture of its
  entry, and never one of a merge.
- `answer::carry` decides from the screen read at the press whether the PIN is needed, never from
  the button: only `pin.rs` can make the `pin::Right` it asks for.
- `src/bot/pin.rs` alone writes `answer_pin`. A try is counted on disk before the PIN is compared,
  and answered after its result is written; `Inner::pin_try` is held meanwhile. `locked_at` alone is
  the lock. A fifth try that a kill left is made the lock by whoever next holds `pin_try`.
- The lock is asked in `before_send` at each send. It takes the buttons off the copy that is sent,
  not off the layout that is kept, so they come back after `kureha pin unlock`.
- The PIN lives in `pin::Typed`, whose `Debug` shows nothing. Never put it, or the text it came
  from, in a log line, an event, an error or a prompt.
- Install no `tracing` subscriber and no backend of the `log` crate: serenity writes a payload it
  cannot read to them, and that of a form holds the PIN. `tests/answer_pin.rs` checks that there is
  none.

## The "why now" under a DM entry

- The pending-list DM makes one model call (`KUREHA_MODEL`, 20 s limit, `src/bot/why.rs`). The
  model is handed each entry's id, heading, recommendation, age and blockers, and the schema of
  `kureha schema proposal`; its answer is read through that schema, and a `why_now` is shown only
  when its proposal names exactly one entry whose id was handed over and is still on the screen
  when the answer arrives. Counts, ages and refs on the line come from the program only.
- A failed model, a closed gate, the limit, or an answer that does not read leaves the DM as it
  was before: no "why now", the DM still goes.

## When makiba cannot be read

- kureha keeps, per source, the time of its last good read (`src/bot/health.rs`; in memory, so a
  restart starts the clock again). A read that fails (command, JSON or interface error) is a log
  line; once the source has been unreadable for `KUREHA_UNREADABLE_MINUTES` (default 10) one DM
  names the error text kureha got, and no DM follows per failed read. When it reads again, one DM
  says how many entries are pending now.
- Whether the person was told is written in one place: the outbox's sender, once Discord accepted
  the warning or the recovery. Just before the send it checks the DM is still due, and drops one
  the source's state has moved past. A DM a stop cancelled, a closed gate refused or Discord
  refused marks nothing, so it is told again by a later read; stop and resume do not touch it.
- `makiba screen model` runs under a 30 s deadline (`screen::READ_DEADLINE`). At the deadline the
  child's process group is killed and reaped, and the read fails like any other failed read, so
  a hung makiba is counted as unreadable; a late answer is never used.

## When the mail folder cannot be read

- With `KUREHA_MAIL_DIR` set, `kureha bot` reads the Maildir folder every `KUREHA_MAIL_MINUTES`
  (default 5) through `Bot::mail_loop`; unset, it reads nothing. The morning list's read of the
  folder (`read_mail_for_list`) is skipped when that timer read within its interval.
- `KUREHA_MAIL_DIR` names one folder, or several as full paths separated by commas
  (`mail::folders`, kureha#231; only a comma before a `/` separates), such as the inbox and the
  folder of sent mail. A message takes part once: a file whose `Message-ID` the record holds under
  another name makes no row (`mail::read_all`), so of two copies the one read first stays. Where a
  mailing list hands the person's own mail back under the list's address, name the sent folder
  first. `deleted.message_key` (a hash of the `Message-ID`) keeps the copy of a forgotten mail out.
- Two folders can use one file name, so while several are read a row's `detail` holds `folder`, the
  folder it was read from; it follows the mail once another folder holds the same content and the
  first has no file of that name. **Known limit, accepted by the person (kureha#231):** a mail both
  moved to another of the folders and changed in content between two reads keeps its old content,
  or, with no `Message-ID`, is in the record twice. Letting the other folder's file take over there
  would let a mailing list's copy replace the person's own reply once they delete the sent one
  (`tests/mail_folders_names.rs`).
- A failed read is a log line; once the folder has been unreadable for `KUREHA_UNREADABLE_MINUTES`
  one DM names the error (which names `KUREHA_MAIL_DIR` and the folder), and one more says it reads
  again. It goes through the same `health.rs` marks as makiba, under the source name `mail`. Of
  several folders each has its own mark and its own `connector_read` row, `mail:<path>`; one that
  fails does not stop the others, and its "last read at" stays.
- A connector last read longer ago than `KUREHA_STALE_MINUTES` (default 60; `connector_read`,
  `bot::connector`) is told once per stale spell: `Bot::tell_stale` (run by `mail_loop`) queues
  the DM, and the outbox's sender calls `connector::told` only once Discord took it.
- A folder another program fills reads well after that program stopped, so `Bot::tell_silent`
  (also run by `mail_loop`, after the read) tells once per silent spell that no new message was
  read in for `KUREHA_MAIL_SILENT_HOURS` (default 24), over all folders together, and once more
  when mail arrives again (kureha#233, `connector::silence_due`). The last arrival is the latest of
  the `mail_arrived` events (one per folder read that brought a `source_ref` the record did not
  hold, so forget cannot move it back), the rows' first versions, and `mail_first_read` (so a
  folder that never held a message is told too). The marks `mail_silent_told` and
  `mail_back_told` are written once Discord took the DM.
- With `KUREHA_MAIL_STATUS` (kureha#361, `mail_fetch.rs`) the fetching program says itself when it
  last fetched well and why it fails, and `tell_silent` tells nothing. `mail_loop` reads that file
  after the folders. A good one goes into `connector_read` as `mail-fetch` (`last_read_at` its
  `last_good`, `position` its word), so `tell_stale` tells a time that stands still; one that gives no
  good fetch goes through the `health.rs` marks under the same name, with its reason. Both DMs hold
  the reason they give, and the sender drops one whose reason changed. The row goes when
  `KUREHA_MAIL_STATUS` or `KUREHA_MAIL_DIR` is taken away. The file's form is an interface with the
  programs outside (`docs/google-read.md`, section 3).

## Today's events (kureha#444)

- `src/bot/calendar.rs` alone reads the file of `KUREHA_CALENDAR`: `Bot::calendar_loop` every five minutes, also
  with no mail connected, and the morning list itself before it is made. kureha makes no call to a calendar. The
  file's form is an interface with the programs outside (`docs/google-read.md`, section 2).
- A file with one fault changes nothing. What the log says of it holds no word of the file but one of `failing`.
  Each read, the list's too, tells `health.rs` what it found, so a warning that waits is dropped once untrue.
- Each version of an event is one row (`source` `calendar`): `detail` what is shown, `body` the notes. Which
  versions stand, and the period they were fetched for, is the `position` of the `connector_read` row `calendar`,
  which has no time. The row `calendar-fetch` is as `mail-fetch` above, told by the same code; `calendar_loop` tells it, `mail_loop` the rest.
- An event is shown only while its row is there, and none is written whose `source_ref` was forgotten.
- **No event reaches a model.** No matter is made of one, and a query that hands rows of `source_observation` to a
  model names its source.
- An error of the record leaves the list's slot open: a list without the events would say that there are none. That
  they are not known is one line in a list that goes out anyway. `tests/calendar_file.rs`.

## Mail that needs a reply

- After each timer read of the mail folder, while the gate is open, `Bot::mail_loop` runs one pass
  of `needs_reply::judge_new_mail` (`src/bot/needs_reply.rs`, kureha#139). The messages that take
  part are the latest version of each mail message whose `detail` has `thread`, `from` and a valid
  `date`, ordered by (`date`, the person's message below anyone else's, row id).
- First, an open `needs_reply` matter whose thread has a later message from `KUREHA_MAIL_SELF` is
  set `done` (`needs_reply_closed` event, ref `matter@<id>`, empty detail); the morning list does
  the same before it lists. Neither `needs_reply_*` event holds the mail's thread header: the
  append-only log is out of forget's reach, so the judged event's detail is only
  `outcome=<yes|no|undecodable|unreadable> handed=<ids>`. Events written before kureha#153 may
  still hold `thread=<header>`; they stay (the trigger `event_is_append_only_d` is not dropped).
  To count them: `SELECT kind, count(*) FROM event WHERE kind IN ('needs_reply_judged',
  'needs_reply_closed') AND detail LIKE '%thread=%' GROUP BY kind`.
- Then the program picks at most 5 threads whose newest message is from someone else, with a kept
  body, not in `deleted`, at most 7 days old, with no open `needs_reply` matter and no
  `needs_reply_judged` event for that newest row (`mail-row@<id>`); threads never tried come
  first. With `KUREHA_MAIL_SELF` empty nothing is picked.
- Handed to the model per thread: the newest 5 messages with a kept body, each only as `n`,
  `from_person`, `date` and its decoded text (at most 4000 characters of it; see "What of a mail
  reaches a model" below). Each handed row gets a `handover` row (`provider` `model-command`, `model` `KUREHA_MODEL_NAME`) in the same
  transaction that reads it, before the call. The call goes through `Inner::ask_about_mail`, so through
  the gate, the day's call cap and `money::Priced`.
- The answer is read as `{"needs_reply": bool}` and nothing else; another answer is refused whole
  (`outcome=unreadable`, not asked again). A failed call writes `needs_reply_failed` and ends the
  pass. On `true`, after checking again that the row is still the thread's newest with a kept body
  and that no open matter is there, one `matter` (`kind` `needs_reply`, `written_by` `ai`,
  `summary` the row's subject) names the row. Nothing is sent.
- A thread whose newest message has no text part that decodes and at least one part that cannot be
  decoded is not asked about: no call, no `handover` row, no matter; its row gets
  `needs_reply_judged` with `outcome=undecodable handed=` and is not picked again. Such rows are
  counted from the `event` table: `kind = 'needs_reply_judged'` and `detail` containing
  `outcome=undecodable` (ref `mail-row@<id>`).
- The person ends a matter by the button `返信不要にする` (`src/bot/dismiss.rs`, kureha#229), on the
  draft's DM and on the DM that says no draft could be made (also when either is sent again at a
  start). The press, and nothing else, sets the open matter `dropped`; in the same transaction every
  approval of its drafts is revoked (`approval::revoke_matter`), every send of them still waiting is
  cancelled as the cancel button does it (`gate::cancel_matter`), and one `needs_reply_dismissed`
  event is written (ref `matter@<id>`, detail `draft=<id|none> revoked=<ids> cancelled=<numbers>`).
  A second press writes nothing. `done` means the person answered, `dropped` that they dismissed it;
  code that lists matters or drafts reads `open` ones only. A newer mail of the thread is judged as
  any other, also one that came while the dismissed matter was open. The press is written and
  replied to as the cancel button's is (kureha#305, "The send gate").
- Before its first draft try a matter has no DM, so no button. A morning list already queued at the
  press still names the mail.
- Mail's share of the day's calls (kureha#228, `src/bot/cap.rs`): the `needs_reply` and `draft`
  calls together take at most `KUREHA_MAIL_DAILY_CAP` of the day's `KUREHA_DAILY_CAP` calls
  (default 120, or three fifths of the day's cap when that is less); the rest stays for
  everything else. Each such call is a `model_start` row with `mail` = 1, written before the call,
  so the count survives a restart. When the share or the day's cap is used up, neither pass hands
  a row over, asks or writes a `needs_reply_failed` or `draft_failed` event; the mail waits for the
  next day (the machine's local day, as the day's cap). The needs-reply pass still sets aside the
  mail that cannot be decoded. A call about mail is taken (`Inner::take_mail_call`) before the
  mail is handed over, given back when it does not start, and run by `Inner::ask_about_mail`; a
  new kind of call about mail does the same.

## What of a mail reaches a model

- Every place that hands mail text to a model (the needs-reply pass and the draft executor,
  `src/bot/draft.rs`) reads the stored message through `mail_text::read` (`src/bot/mail_text.rs`,
  kureha#144) alone; no header is handed. MIME parts are split by their boundary,
  `quoted-printable` and `base64` undone, and the part's charset decoded: absent, `us-ascii` and
  `utf-8` as strict UTF-8, any other WHATWG label through `encoding_rs`, with no replacement
  character.
- Only `text/plain` is handed, and `text/html` reduced to text where no plain alternative
  decodes. An attachment (any disposition other than `inline`, comments aside, or any
  `filename`/`name` parameter, RFC 2231 forms included) or a part that is not text is the line `[attachment left out]`; its content,
  name and type are not handed. A part that cannot be decoded is the line
  `[undecodable part left out]`, never its bytes; so is a part that gives `Content-Type`,
  `Content-Disposition` or `Content-Transfer-Encoding` twice, or its `charset` or `boundary`
  twice or in an RFC 2231 form (`charset*`), which are not read. A part stored as it came (no transfer encoding)
  in a charset other than UTF-8 decodes only when it is all ASCII (such as ISO-2022-JP): the
  connector stores the message as UTF-8 with replacement characters, so other bytes are lost.
- The needs-reply pass cuts the decoded text to 4000 characters; the draft executor hands it whole.
- The morning list shows the open ones before the awaited section: `返信が必要なメール {n}件`
  and the subject, the sender and the day of each, from the record only. A list with only
  these lines goes out, also when makiba cannot be read.
- The morning list also names the mails kureha could not read and so did not judge (kureha#150),
  between the needs-reply section and the awaited section: `読めずに判断できなかったメール {n}件`
  and at most 5 lines of the same form (newest first), then `…ほか{N}件`. A thread counts while
  its newest message is not the person's, has a kept body, is at most 7 days old and its row has a
  `needs_reply_judged` event with `outcome=undecodable` (`needs_reply::undecodable_rows`), so it
  drops out when the person answers, a newer message comes, or the mail is forgotten. The section
  is absent at zero, and shows nothing of the body. The pending entries are cut so that the
  smallest form of every mail section (heading, first line, "more" line) always fits in the DM.
- While no call is left for mail today, one line between those two sections says how many threads
  wait unjudged for that reason (`Text::MailUnjudged`, `needs_reply::unjudged`, kureha#228); a list
  with only this line goes out too. With calls left it is absent: the next passes judge them.

## A draft for each needs-reply matter

- After the needs-reply pass, while the gate is open, `Bot::mail_loop` runs one draft pass
  (`Bot::draft_matters`, `src/bot/draft.rs`, kureha#140). It picks the open `needs_reply`
  matters with no `draft` row and no `draft_refused` event (ref `matter@<id>`): those never
  tried first (oldest matter first), then those whose last call failed (oldest failure first).
  It makes at most 3 model calls a pass (`draft::PER_PASS`), and a failed call ends the pass.
- Each run is #100's executor (`draft::write_with`), asked through `Inner::ask_about_mail`, so through
  the gate, the day's call cap and `money::Priced`. `handover` names `model-command` and
  `KUREHA_MODEL_NAME`. The message the matter names is read at its latest version, and the draft
  is bound to that version. Another message of the thread is handed only at its latest version,
  when that version keeps its body and is not in `deleted`; an older version is never handed.
  Rows of another account or source are never handed.
- A stored draft is offered with #104's DM (`approval::offer`). The outbox sends an offer Discord
  refuses (or whose DM channel cannot be opened) again with its doubling wait, the same message
  and `approval_offered` record, until Discord takes it, a stop cancels it, or the draft no longer
  waits (kureha#157; `approval::offer_due`, asked before each try). An accepted offer writes
  `approval_offer_sent` (ref draft id); `approval::run` offers at a start only the waiting drafts
  that have none, so an accepted one is not sent again. A failed try is `send_failed` with the ref
  `draft@<id>`.
- A refusal (no source, expired, unreadable answer, record error) writes `draft_refused`, and the
  matter is not tried again. A failed call (also a money refusal) writes
  `draft_failed`, and the matter is tried again in a later pass. The person is told once per
  matter and outcome: a `notice` row (`queued`) and a `draft_told` event
  (`outcome=<o> notice=<id>`), written in one transaction. The DM is `draft::words` and a line
  `件名: {summary}`. It is sent through `Outbox::enqueue_notice`, so it is retried until Discord
  takes it and replayed at start while it is `queued`. One that a closed gate refuses is marked
  `dropped`. Nothing is recorded or told for a matter that is no longer open when the answer comes. These DMs are not counted in the day's cap of non-urgent notices.

## The model child's network (kureha#155)

- On Linux (macOS: the section below) every model child of the bot runs in a user and network
  namespace of its own (`src/bot/netns.rs`), whose only interface is its own loopback. Before its exec the child makes
  a listener on `127.0.0.1:3128` there and hands it to the bot; `HTTPS_PROXY` (and
  `https_proxy`, `HTTP_PROXY`, `http_proxy`) point the child at it. A seccomp filter refuses the
  child every socket family but IPv4, IPv6 and netlink, every socketpair but a stream one, and
  io_uring: a Unix socket by path reaches out of any namespace (the user's service manager could
  start a process that reaches any host).
- The relay in the bot (`src/bot/egress.rs`) passes a connection only when it is `CONNECT
  <host>:443` for a host of `KUREHA_MODEL_API_HOSTS` (host names separated by commas; default
  `api.anthropic.com`) and its first TLS record is a ClientHello naming that same host, with no
  Encrypted Client Hello. Then it dials the host and copies bytes both ways; it never decrypts.
  Anything else gets 403 or is closed, nothing is dialed, and a log line names the target. The
  relay ends with its child (`Children::relays()` counts the live ones).
- A refused target is told to the person once per bot run by DM (`Bot::egress_loop`):
  `モデルの子プロセスが {host} へつなごうとしましたが、ネットワークの絞りで断りました。モデルのサインインの更新などに要るホストなら、KUREHA_MODEL_API_HOSTS に足してください（いまは {hosts}）。`
  A model call that fails after its relay refused something names it in its failure
  (`the network bound refused: <host>`), which the draft and needs-reply events carry.
  `http-intake.logs.us5.datadoghq.com` is a telemetry host Claude Code asked for in a real run
  (2.1.354, 2026-12-22): it answered without it, so it is not to be added.
- At start, `kureha bot` and `kureha doctor` (its `KUREHA_MODEL` line) apply the bound to a
  throwaway child, which must fail to reach 192.0.2.1 by TCP and UDP and to make a Unix socket,
  and must reach the bot through the handed listener. A host without unprivileged user
  namespaces (`unshare -rn true` fails), or where any step fails, does not start the bot, with
  a Japanese line naming the step. `tests/egress.rs` runs the bound for real, so CI lifts
  Ubuntu's AppArmor hold on user namespaces; those tests fail where namespaces are missing.
- Not bounded: inside the TLS tunnel the child can make any request to the API host (another
  account's key, the provider's server-side web tools). That needs a child with its own tools
  on. Writing files other programs may run later is closed by kureha#160 (below).

## What the model child may write (kureha#160)

- A model child writes, makes, removes or renames only beneath its own fresh working folder,
  and writes `/dev/null`; it reads everything but the protected files and the outside program's
  folders (below), as before (`src/bot/isolate.rs`). Two Landlock layers, which the kernel intersects: the base layer, built
  once at start (reading on the complement of the protected files, every right beneath the
  isolation's work root `<temp>/kureha-isolated-<pid>-<k>`, writing `/dev/null`), and a layer
  built at each spawn (the writing rights beneath the child's own folder `<root>/<n>` and on
  `/dev/null` alone). A child cannot write another running child's folder.
- A model child gets no descriptor but its stdin, stdout and stderr, on Linux and on macOS: neither
  isolation judges a read through one that is open already, such as a file the shell that started
  kureha held open (kureha#349). `NoInherited` in both `isolate` modules marks every other one
  close-on-exec, whatever the limit of open files is; where that fails no model program runs.
  `makiba`'s commands still inherit them. A child with neither isolation nor bound (the tests'
  stand-ins) does too.
- The working folder is also the child's `HOME` and `TMPDIR`, so a model CLI's own state
  (`~/.claude/`, `~/.claude.json`, caches, its temp root) lands there and is removed with the
  folder when the child ends. Nothing a child writes is read by a later process.
- With a fresh `HOME` the CLI has no sign-in: `KUREHA_MODEL_ENV` (names separated by commas)
  passes variables from the bot's environment, such as `CLAUDE_CODE_OAUTH_TOKEN` from
  `claude setup-token`. A name that is not a variable name, or one kureha sets for the child
  (`HOME`, `TMPDIR`, the proxy variables; `config::MODEL_OWN_ENV`), stops the bot with a
  Japanese line.
- At start a throwaway child under both layers must fail to open each protected file, fail to
  make an entry in a sibling folder of the root and outside the root, and make one in its own
  folder; otherwise the bot does not start, with a Japanese line naming what failed.
- Measured on Claude Code 2.1.353 (2026-12-21, on the person's host, outside any sandbox, with
  `HOME` and `TMPDIR` a fresh folder and `CLAUDE_CODE_OAUTH_TOKEN` passed): `claude -p --tools ""
  --strict-mcp-config` answered and wrote `.claude.json`, `.claude/...` and its temp entries
  (`cc-socks`, `claude-<uid>`) inside that folder. One write outside it could not be
  attributed to that run (`~/.claude/plugins/store/cc-plugin-diff_builtin-*.json`; the
  person's own running Claude Code may have made it). Under the layers such a write is refused
  and the model call fails; it never widens the bound. Not measured under the layers
  themselves in CI (no credential there).
- The hosts a `claude -p` signed in by subscription needs to renew its sign-in were not
  measured; the DM above names one at its first refusal.
- If `KUREHA_MODEL` leaves the child's own tools on (for `claude -p`: web fetch, web search, a
  shell), text in a mail can steer it into carrying a thread out through the API host. Run
  `KUREHA_MODEL` with those tools off. `kureha doctor` reads the setting (`src/model_tools.rs`,
  kureha#156; the argument list only, nothing is run) on the `KUREHA_MODEL` line: `ok` when it
  reads `claude -p` with `--tools ""` (or `--disallowedTools` naming Bash, WebFetch and WebSearch)
  and `--strict-mcp-config`; `FAIL` when it reads the tools left on, and `FAIL` with "cannot
  tell" for another program not declared in `KUREHA_MODEL_NO_TOOLS`, a wrapper, a flag it does
  not know, or no `--strict-mcp-config` (MCP servers of the child's own home can add tools). The
  bot does not start with either (kureha#161).

## makiba's keys and the model child (kureha#272)

- The protected files are the DB with the files named after it, the token, and makiba's five key
  files: `person.key`, `operator.key`, `approval.key`, `gate.key`, `reader.token`.
  `src/makiba/keys.rs` finds them by makiba's rule (its `src/cli.rs` at ccb3b96d; a unit test
  holds the table) from kureha's own environment, and follows every link on the way.
- A key is protected by its name, with every name that begins with it: one made after the start, also
  in a folder made after it or in the place of a folder at its name, is refused too. On macOS the
  profile refuses each name in any letter case, by a pattern beside the prefix; a part of the path
  with a character outside ASCII is refused as any name in its place (decided: too much, never too
  little). A key that is not there does not stop the start; one the throwaway child can open does,
  and on macOS one with a second hard link.
- `Bot::protected_person_key` gives the person key's path when this start protected it, `None` when
  not (no folder for it, for one). What uses the key asks there and uses that path.
- **Known gap on Linux, accepted by the person (kureha#272):** a file or folder that was there at the
  start and is moved to a key's name or a key folder's place keeps its reading until the next start.
  The other limits are at the head of `src/makiba/keys.rs`.

## The outside program's folder (kureha#317)

- `KUREHA_DESK_DIR` names the folder of the outside program that looks into questions ("the desk" of
  `docs/outside-job.md`): its key, its record, its texts. No model child can read it, nor anything
  in it or made in it later. `src/bot/desk_folder.rs` holds the rules, both isolations the refusal.
- The first act of a start writes the path given, and where each path of the record leads now, into the
  table `desk_folder` (`Isolation::note_desk_folders`, kureha#341). `main` calls it before the model
  command is judged, and in the macOS service before the log opens, so that a start that stops on any
  other setting leaves no folder unknown. It never ends the start, starts nothing that lasts, reads no
  token, and with no folder set and none in the record makes and says nothing. A new way for a start to
  end goes after that call, with one exception (kureha#429, the person's decision): a start refused
  the record, since another `kureha bot` holds it or since that cannot be checked
  (`service::hold_early`), ends before it and writes no folder, so that it changes nothing. Such a
  start makes no isolation, runs no model and prints no folder line.
- `Isolation::for_bot_or_no_model` alone makes the bot's isolation. It writes the same paths again before
  the rules are built (a link may have turned), and refuses every path of that table. No start, setting,
  DM or model changes or removes a row, so taking the setting away opens nothing. No event, DM, page or prompt holds a path of it.
- **One thing alone removes a row (kureha#342): `kureha folders --open <number> --code <code>`, typed by the
  person while no bot runs** (`desk_folder::folders`). The code is made of what the step before showed, and
  all of it is looked at again in the transaction that deletes. Every row that leads to the folder goes at
  once; an event `folder_opened` holds the number and the count. It refuses a folder that a setting of the
  shell or of the service names, that a look-up was handed to (a row of `job` with `called_at`), that a
  mount has a part in, or that cannot be listed whole, and every folder while the service's settings cannot
  be told (`doctor::of_service`). It is no guard against a program that runs as the person. A new setting
  that names such a folder is asked there too: it comes from `config::desk` and `config::fetched_into`.
  `tests/folder_way_back.rs`.
- The model's command counts at every place it could come to be at, there or not: each folder of `PATH` up to
  the first full path that has it (`Kept::found`). So its folder is refused also during its update.
- The start says that the folder set is known, and doctor's `desk folder` lines say it for the service's
  settings and for the shell's, with one check code (`desk_folder::code`). `ok` there is what the person
  waits for before a key goes in (`README.md`, "The outside program's folder"): whatever cannot be told
  is a `WARN`, and those lines hold no path.
- No folder is written without `HOME`: it could then be the home itself. The record may still be made.
- A folder is refused whole and exactly, with no neighbour whose name begins the same. So its own
  name must be ASCII without `"`, `\`, `[`, `]` or `^`, and it may not hold the home, the temp
  folder, the DB, the token or the model's command, nor lie among the system's own folders or in a
  work root of the model children. On Linux this goes for every place a mount shows it at. Such a
  folder is not written.
- With such a folder, with `KUREHA_DESK` and no folder there, with a file in the folder that has a hard
  link outside, with a folder that cannot be listed, or when the throwaway child opens it, the bot starts
  and no model child does in that run (kureha#335). That only the folders stand in the way is known by
  building and proving the isolation once more without them; when that fails too, the bot does not start.
  That second isolation never leaves `desk_folder::for_bot_or_no_model`; makiba's person key alone does.
- "No model in this run" is a mark of its own on `Children`, set once by `bot::start` and never lifted: a
  resume word opens the gate, not this. **A new place that asks the model, or hands a text out, asks
  `Children::no_model` first**, before it counts a call, looks at the caps, writes a `handover` row or
  uses up a slot. `src/bot/no_model.rs` has the reasons, their words, the events and the DM. The event, the
  DM, the answer and doctor's `last start` line hold no path; the start's log line does, and doctor's
  `KUREHA_DESK_DIR` line, which judges the shell's setting, as before.
- Such a start does not try the network bound (kureha#155, kureha#221), since nothing would run under it. A
  fault there shows at the next start with a model, which it stops as always.
- kureha never empties a folder to make one of its own there (`workroot::first_free`): the outside
  program's may stand at that name.
- What stays open is at the head of `src/bot/desk_folder.rs`.
- **The folders things are fetched into go the same way (kureha#441):** `config::fetched_into` names them,
  today those of `KUREHA_MAIL_DIR`, each with its `cur`, `new` and `tmp`, since any of these may be a link, and the
  one the file of `KUREHA_CALENDAR` is in, which kureha does not read through a link for that reason. They
  are written into the same table, refused, proved and, where they cannot be, handled as above. None has to be
  there, and the start's "known" line and the check code stay the desk's alone. Each path is written by itself:
  of a Maildir whose own name cannot be held, the three inside are. A setting that names another place where a
  program outside puts mail, events or the like adds that folder to `fetched_into` in the same change. The words
  for the person name every setting, since a row does not say which one gave it. `tests/fetched_folder.rs`,
  `tests/calendar_file.rs`.

## The outside program's command (kureha#318)

- `src/gate/desk.rs` alone builds and starts the command of `KUREHA_DESK` ("the desk",
  `docs/outside-job.md`), and alone reads what it prints. `tests/desk_call.rs` holds that no other file
  names its arguments. `src/gate/job.rs` alone calls it (below).
- A text goes out by `Caller::ask` alone, on stdin and never as an argument. Its `may` is asked
  immediately before each attempt to start: the caller gives it the stop, the gate and
  `Children::no_model`. `NotStarted` means that nothing ran. After a start, all that is not a clear
  yes or a refusal is `Asked::Unknown`, and the text is never asked for again.
- The command gets `PATH`, `HOME` and `LANG` and no setting of kureha's. The log is told the verb and how
  it ended, never what it printed, a key or a folder.
- An answer reads whole or not at all: each command has its own form (`who` a `most`, the others a
  `job` or a refusal), words come from closed lists, and an answer that contradicts itself is unread.
  Three odd ones are read on purpose (`docs/outside-job.md`, section 4, "Odd answers that are read").
- The seven limits have no value in the code, in no default, message or example; the first values are
  in `README.md`. A wrong one is a cause in `Settings::Off`, never an error that ends the start.
- `src/gate/stdin_run.rs` runs one command with a text on stdin, a deadline and a bound on each output. It
  knows nothing of the desk: use it for another command that is handed a text, and write no second one.
- `tests/fixtures/desk/` holds what the outside program really printed, byte for byte.

## The record of the jobs (kureha#390)

- `src/gate/job.rs` alone writes the table `job`, one row for each text offered or handed to the desk, and
  alone calls `desk::Caller`; `tests/job_record.rs` holds both. The card in the DM makes them (below). The bot's
  start runs the thread that follows the rows, also with look-ups off; it carries no text.
- A hand-over is three calls: `Jobs::who` and `Jobs::finish` are slow and are called with no lock,
  `Jobs::begin` is the one between them that a caller may put under `gate_op`. The commit in `begin`
  counts as gone out. No row is ever handed over twice, unless its command did not start.
- **A question claims its row first** (`asked_no`, `asked_at`), and its answer is written only while the row
  has that number. A new write of an answer goes through `Jobs::settle`; a new question through
  `Jobs::claim`. No transaction or lock is held while a command runs.
- `cancel_asked_at` and `forgotten_at` win over any answer, also when they were set while a question ran: no
  page is kept and no row is opened. `save` writes no `forgotten_at` and no `request`.
- The person's `中止` is `Jobs::cancel` (kureha#322), one transaction that decides by the row's state then. It
  alone writes `withheld_at`, in `done` and not told, and empties the page with it. Neither mark is ever
  taken back; `cancel_why` goes from `missing` to `person` at a press or `stop` at a stop, and never back.
- **A stop reaches the jobs outside too (kureha#324).** `EventLog::gate_closed_with` closes the gate and has
  `stop_all` mark every job in `calling`, `unknown` and `open`, in one transaction under the lock of `Jobs`
  (`Jobs::stop`); the stop's reply waits for no desk. At a closed gate no command that carries a text runs.
- A stop whose transaction failed is owed, in memory. Every write of `Jobs` goes through `Jobs::write`, which
  marks the jobs first, so no answer gets past it. The gate opens only in the transaction that holds
  the mark (`Jobs::resume`). Never write the table `job` by another way, or open the gate without it.
- Where the record fails at any step for a job that is to be ended, the pass has the desk cancel it from
  memory (`cancel_known`), with no claim. `Running` keeps that apart from every other command about the job; it
  holds in one process, and `service::hold_record` lets only one bot run on a record.
- The event `job_stop` names the jobs a stop ended; the resume's reply tells those since the last resume.
- `called_at` puts a job in its month and never changes once the text is out; waits run from `wait_from`.
- What a job counts with is in `counted` alone. The figures are the desk's word.
- Which ends are still to be told is the condition `DUE` alone, and only `Jobs::told` writes `told_at`, once
  Discord took every part; `save` writes neither. `progress` is what the desk last said of an open row.
- `passed_sum` and `passed_month` are written once, with the answer that brings the real cost: the card says
  how the month stood then, not how it stands when the card is drawn.
- `Jobs::used` is only shown: with look-ups off it says the month's amount too, and turns nothing on.
- The events `job_state` and `job_cost` and the log hold numbers, states and reasons from closed lists.

## The card of a look-up (kureha#319)

- `src/gate/job_card.rs` (`bot::job_card`) reads the word `調べて`, makes the card and takes its press. It
  alone writes the table `job_card`; all about the job itself it asks of `Jobs`. `Bot::handle` asks it after
  the requests for new work and before the reminders. With `KUREHA_DESK` unset the word is ordinary talk.
- The text is in `job.request` alone: in no event, log line, `utterance` or prompt. It is shown whole in
  both forms of the DM and in every state of the card (`layout::look_up::fits_whole`), or there is no card.
  A new line or state of the card goes into that measure.
- A press finds its card by the name of a message Discord is known to have. The name is new before each
  send. The look at the row, `Jobs::begin` and the look after an error are one hold of `gate_op`; `who` and
  `finish` are outside it. "Nothing was handed over" is said only of the press itself or of a row that was
  read.
- Unlike a request's card (below) it stays `offered` when nothing was handed over, also after a stop and a
  restart. `やめる` asks for no setting, gate or stop.
- `中止` (kureha#322) waits for nothing: no `gate_op`, no acknowledgement, no message on its way. The card's
  name alone is enough for it. Before the first message of a page the loop sees to it that the card
  has the button (`Bot::button_first`).
- `Bot::look_up_loop` is the only sender and editor. `drawn` is NULL from before a call to Discord until
  its answer is written. **An edit without a clear answer is not made again:** it may arrive later, so the
  message is given up under `gate_op` and the card goes anew. A change of the card's words gives `ENDED`
  and `GOES_ON`, the beginnings of `drawn`, a new number, or a card that is there keeps the old words.
- `src/gate/job_page.rs` tells a job's end in messages of its own (kureha#320), from the same loop. What is
  to be told stands in the row alone: nothing is queued in the outbox, and a page from before a stop is
  told after the resume. Each new message goes through `Bot::hand_in`, which looks at the row, the gate
  and the stops immediately before; what is cut off comes again whole, from the frame on.
- The page is text from outside: it goes to Discord as plain text below kureha's own frame, with its links
  written out, and into no prompt, event, log line, `utterance` or draft. Nothing in it is a command.
- `src/gate/card.rs` holds what this card and a request's share: how a card is sent, edited and tried again,
  and how a press is acknowledged. It writes no table and knows no state of a card.
- `kureha forget` and expiry do not reach the text yet. The person decided that a first trial begins
  before they do (kureha#508): when `KUREHA_DESK` may be set, and what is missing meanwhile, is in
  `docs/outside-job.md`, "The first trial, and the order after it".

## The permission to ask an AI outside in a talk (kureha#354)

- `docs/talk.md` is the design. Of it the permission alone is built, and nothing uses it: no text goes out.
- `src/gate/talk_permission.rs` alone writes the table `talk_permission`. `give` makes an offer the permission
  and is called by the approval page alone (`TALK` in `src/bot/approval.rs`), with the offer the form showed.
  `tests/talk_permission.rs` scans for both. A command, a DM, a button of Discord or an answer of a model never
  gives one.
- The running page has a store of links and nonces for `/talk` apart from that of the drafts (`Tokens::of_page`).
  Never let one address take the other's.
- It is in force only when it was given, was told (`told_at`), has not ended, has the `TERMS` of today, and the
  desk, its folder and its currency are those it holds. A change of what a permission lets out, or of what the
  page says of that, takes a new number of `TERMS`: an older permission then counts for nothing.
- `ended_at` is written once and never taken back. Whoever acts on a row writes the end by its day first
  (`standing`), so a clock set back opens nothing. A start on an older record ends every row (`put_back::renew`).
- The words `外に聞く許可` and `外に聞かない` are taken in `Bot::handle` right after the stop: no gate, model or
  record of the talk comes before them. `kureha talk end` and that word need no setting of the desk.
- The three commands take the record from the service's settings file unless the shell sets `KUREHA_DB`, and
  do nothing when that file does not read: a withdrawal in another record would be worse than none.

## The model child on macOS (kureha#111, kureha#221)

- `src/bot/mod.rs` picks the modules by system: `isolate.rs` and `netns.rs` on Linux,
  `isolate_macos.rs` and `netns_macos.rs` on macOS, with the same names inside. What both share is
  in `workroot.rs`. A test that needs one system says so with `cfg(target_os)`.
- On macOS the child's command line starts with `/usr/bin/sandbox-exec` and a profile
  (`src/bot/seatbelt.rs`, built on every system so that Linux CI holds its text). It reads
  everything but the DB, the files whose names begin with the DB's, the token, makiba's keys and the
  folders of the table `desk_folder`; it writes its own folder and `/dev/null`; of the network it has one port
  (below).
- The deny of the protected files names the same operations as the allows (`file-read*`,
  `file-write*`) and stands last. `(deny file* ...)` beside `(allow file-read*)` refused nothing
  (macOS 26.7.5, Intel, 2026-12-22). `job-creation` is not granted: with it, launchd copied the DB for
  a sandboxed program.
- The network's bound (`src/bot/netns_macos.rs`) is one rule in the profile's marked place, since a
  sandbox inside a sandbox is refused there: `(allow network-outbound (remote tcp4
  "localhost:<port>"))`. The bot itself listens at that port of 127.0.0.1 (the child's door), and the
  relay above answers there. Everything else is refused: other addresses and ports by TCP and UDP,
  IPv6, listening, Unix sockets by path and so the system's name lookup. `with_bound` without the
  isolation fails every call.
- Any program of the machine can connect to the door, so the relay first asks for a word: 32 random
  bytes, new for each child, in its proxy variables (`http://kureha:<word>@127.0.0.1:<port>`) and
  nowhere else, never on a command line or in a log. Without it: 407, nothing dialed, nothing told to
  the person, one log line per relay. Doors stay open until the bot ends and are used again.
- **Known gap, accepted by the person (kureha#221):** the profile's `localhost` means the machine's
  own addresses too. A program that listens on one of them at exactly the door's port can be reached
  by the child, and could be handed what the child was given. Holding the port there does not close
  it. Linux has no such gap. The other limits are at the head of `src/bot/netns_macos.rs`.
- At start a throwaway child under the bounded profile must be refused, with the error number of
  `Operation not permitted`, outside addresses, other local ports, `::1`, Unix sockets and listening,
  and must reach the bot at a door; otherwise the bot does not start, with the same Japanese line as on
  Linux.
- At start a protected file with a second hard link stops the bot (the profile goes by path), and a
  throwaway child must be refused each protected file with the system's own words. What is not
  covered is listed at the head of `src/bot/isolate_macos.rs`.
- `tests/isolate_macos.rs` holds the profile's text everywhere and runs real children on macOS. A
  refusal there counts only with its control outside the sandbox and the words `Operation not
  permitted`; `tests/bot.rs` and `tests/model_writes.rs` take any failure for a refusal, so on macOS
  they are no evidence for the protection. Its ignored test `a_real_model_answers_under_the_bound`
  asks the model of `KUREHA_MODEL` for real, by hand. `tests/egress.rs` and
  `tests/egress_ok_call_172.rs` bound a child with no isolation, so they do not pass on macOS.

## The service on macOS (kureha#222)

- `kureha service` uses `src/service.rs` (systemd) elsewhere and `src/launchd.rs` (a LaunchAgent)
  on macOS; `launchd.rs` is built on every system so that Linux CI holds it (`tests/launchd.rs`).
- The LaunchAgent runs `kureha bot --env-file <path>` (accepted on macOS only). That path reads
  the settings file and sets the variables before any thread exists, then sends stdout and stderr
  through a pipe to `BoundedLog`. It must stay `main`'s first branch.
- A new setting the service cannot start without is also checked by `doctor::service`, whose body
  also makes the `service` line of the systemd unit (kureha#248). That one prints no value of the
  settings file: name the setting, not what it holds.

## The pages' ports (kureha#261)

- Four pages listen on 127.0.0.1 only. `KUREHA_PAGE_PORT` fixes their ports (`page::Page`, four in
  a row); unset, the system picks. Every page binds through `page::open`, which tells the person
  why a fixed port could not be had and takes no other one. A new page is added to `page::Page`,
  to `kureha doctor`'s probe through its `refusal`, and to the README's forward lines.
- A page accepts requests from its bind on (its start's other work runs beside the accept loop):
  `kureha doctor` asks a taken port what it is and waits 2 seconds.
- That question is `src/port_probe.rs`, which takes a port number alone and so reaches only the
  loopback; `tests/sender.rs` holds it to that. Whether a port is free is `page::free`.
- A DM kureha sends once and keeps no record of (a page's link, the words about a port) goes through
  `Bot::send_once`: when the DM cannot be opened it waits in the outbox, in memory, with the
  outbox's doubling waits, and a stop cancels it (kureha#269). A sender that asks its record again
  later (a notice with a row, a health or connector DM) needs no such path.
- A link takes its turn (`Outbox::supersede`) before its first wait and before the page can hand
  one out: a waiting link whose page has a newer turn is dropped.
- Through an SSH forwarding the peer is loopback too, so the peer check says nothing about which
  machine the person is at; the token and the nonces are what stop others.

## Putting an entry off

- A pending DM of a bot with an event log carries two buttons, "1時間後" and "明日9:00"
  (`src/bot/later.rs`). A press puts off the entries that DM announced as new and still pending:
  one `promise` row for each makiba id (`observation_id`, absolute `review_at`, `state`, `made_by`), with a
  `promise_made` event. The same interaction twice is one row; a later press on the same entry
  replaces its waiting promise. The press is deferred at once and answered by a followup, also
  while the gate is closed.
- "明日9:00" is 9:00 on the next day in `KUREHA_TIME_ZONE` (an IANA name; unset, the system's).
- `Bot::promise_loop` reads the earliest waiting `review_at` from the table at every wake (at most
  60 s apart, and woken by a press or a resume), so a restart rebuilds it. At the time, an entry
  still in `present` comes back as a DM of its own (a `notice` row with a `return_notice` row, ref
  `promise-dm@...`) with the same two buttons; a gone one is marked `gone`. Nothing fires while
  the gate is closed. Return notices are sent by this loop alone, never by `resend_queued`.
- A sent DM with the buttons keeps its message id (`notice_message`). After each read, a sent DM
  none of whose entries is still present is edited to have no buttons, once: a laid-out one, or its
  stand-in, to say that the entries it announced are gone, any other to its same text
  (`buttons_off` marks it, so also across a restart; an edit Discord refused is tried at the next
  read). A press on a button of a DM not yet edited answers that the entry is no longer pending
  and writes nothing.

## What the person asks to be told of (kureha#359)

- `bot/remind_read.rs` reads a request with no model call, and only from a message of the person's own
  DM: `remind.rs::at_arrival`, called by `Bot::handle`, is its one caller (a test holds that). A plain
  one is remembered; any other becomes a card, a question or talk. Never read a request out of mail or
  makiba's text, and out of a model's answer only by a mark (below), which remembers nothing.
  Changing a sentence's result is a change of its inline table.
  Where a part of the time may stand unread beside it, offer no time, not even on a card.
- A request, and a press on a card's time, is held to the stops counted as it arrived, before
  anything that can wait. The write takes `gate_op`, opens an immediate transaction and compares with
  them last. Its task is not in `inner.work`, so a stop does not abort it. An answer with no row goes
  past the outbox (`send_direct`), so that a stop drops none.
- Table `reminder`: `asked` owes a card, `waiting` a receipt, `told` the DM of its time; `cancelled`,
  `declined` and `lapsed` owe nothing and hold no words, neither in the row nor in its DMs' rows. An
  event of kind `reminder` holds the id, the state and the time, never the words.
- `Bot::remind`, in `promise_loop`, is the only sender of these DMs. At each wake with the gate open it
  fires what is due, then writes a new row for each DM owed that is neither `sent` nor held by the
  outbox. So after a stop, a restart or a lost hand-over the DM comes again (`NoticeKind::Reminder`
  is the one kind that does): rather twice than never. A sent DM whose mark failed is kept in the
  outbox (`unmarked`) and marked at a later wake. The sender asks right before Discord whether the
  words still hold (`remind::in_time`): one that became late while it waited for a retry does not go.
- `due_local` is the clock time the person read: it holds when `KUREHA_TIME_ZONE` changes. A distance
  (`10時間後`) has none and keeps its instant.
- A told one is open until the person marks it done (kureha#375). `later`: told, and put off to
  `due_at`; it owes nothing until `look` makes it `told` again, and counts as waiting wherever `waiting`
  does. `done` owes nothing and keeps its words until a forget. `remind::settle` writes both, for
  the buttons of the DM that tells and `済んだ` in the list; a time there can bring back a done one. It
  writes at a closed gate. A corrected time of a told one writes `later` too.
- The last press holds, by Discord's interaction ids: `reminder_press` keeps the greatest per reminder,
  of a refused press too, and one that is not greater changes nothing. A put-off turns the `due` rows of
  `reminder_notice` into `past`, so that an earlier telling is never taken for that of the new time.
- A button's id holds the clock time it shows, so that it does that also after the settings changed.
- After a change of the zone `due_at` is put right only at the next wake with the gate open. Whatever
  reads it before that goes through `remind::instant`, or compares `due_local`.
- `kureha forget --before` deletes the reminders made before the time, in any state
  (`store::forget_all_before`), and empties each morning list that names one, by `reminder_listed`.

### The list of what is remembered (kureha#379)

- One word (`text::REMINDER_WORDS`) brings it, with no model call and past the outbox: it has no row, so
  a forget has no further place to reach. A press on it is acknowledged with `Discord::acknowledge`,
  never `defer`, and `answer_deferred` edits the list in its place, read anew under `remind_drawing`.
- Every press or form that changes a reminder asks `remind::newer`, in the transaction that writes. A
  new one must too.
- `deleted` owes nothing. Its row in `reminder_deleted` has a name of its own, new for each deletion,
  the state it had and the time until which it comes back. `look` then makes it `cancelled` and empties
  its words; the row stays until a forget, so that its button can say why it does nothing.
- A put-back refuses the button of a deletion, so `remind::renew` gives it a name that begins with
  `again-`, and the list names those still to be taken back (`remind::cut_off`, kureha#493). The put-back
  DM counts them by the same function. No other writer makes such a name, and `until` is never written.
- A change of a reminder's words or its deletion goes through `remind::withdraw`: queued DMs and morning
  lists that hold the old words are dropped, and what is owed is written anew.
- The form of a correction comes back as `Incoming::Words`, never as `Form`, which is the PIN's alone.
  It is held to the stops as a message is. Its ticket is in memory, taken out at the first arrival.
- A time in it that is not settled writes an `asked` row that `replaces` the reminder, only while that is
  open. A press on it changes that reminder and never makes one (`remind::on_card`). The link stays when
  the card ends, so that a forget of the reminder takes the card too, whenever it was made.

### What the model may hand in with its answer (kureha#373)

- `src/gate/mark.rs` (`bot::mark`): the prompt of a talk offers a line of the form
  `<word> <kind> {fields}`, the word new for each call. `Word::take` is the one way from that answer to
  what is shown or recorded, and takes out every line with the word. A mark only proposes: its kind's
  owner checks the fields and makes a card. A new kind is a name, a line in the note and a reader; it
  changes neither `Word::take` nor `run_work`'s way with the answer.
- The kinds are `remind`, owned by `remind.rs`, `request`, owned by `request.rs`, and `decision`, owned by
  `decision_answer.rs` (both below). A
  dropped line carries its kind when that was offered, so that each owner tells of its own. The card's row is written by `remind::hear`, not by the
  talk's task, which a stop aborts: it gets the mark once every part of the answer is queued, and an
  aborted talk hands it nothing. It compares the stops of the message's arrival last, and looks in the
  same transaction whether every turn the model was handed is still recorded (`history::all_there`).
- The row's `made_at` is the time of the message's own `utterance` row, so a forget takes both or none.
- The note says the date and time and never the zone's name. A test that compares a talk's prompt or
  its echo takes the note out with `tests/common/note.rs`, which holds its whole text.

## New work the person asks for (kureha#353)

- `src/gate/request.rs` (`bot::request`) makes a card of a DM that begins with the receiver's word and a
  colon, and hands its text over at the person's press. It alone writes the table `request`. Who takes a
  request is a `Receiver` given to `Bot::set_receiver`; the file names no makiba.
- For a message without the word the model's mark `request`, with no fields, asks for the card (kureha#377,
  `tests/request_everyday.rs`). It says only that: never give it a field, the card's text is the message.
  It is offered while a receiver is set that says what it takes (`Receiver::takes`), else the prompt is as
  before. `request::hear` writes the card in a task that a stop does not abort, once no part of the answer
  is on its way (`Delivery::ending_with`) and Discord took the card of a reminder out of the same message
  (`remind::card_owed`, by its number). `made_at` is then the time of the message's `utterance` row, which
  must still be there.
- `src/gate/to_makiba.rs` (`bot::to_makiba`, kureha#378) is the one receiver, and the one file that knows
  `KUREHA_MAKIBA_REQUESTS`, the arguments of `makiba request` and its exit codes
  (`tests/request_makiba.rs`). Held is 0 with the promised line; refused is 2, 4 or 5; all else is not
  known. Unset, the word is ordinary talk; set but not usable (another value, makiba not connected, no
  protected person key, help without `Since makiba#2908`), the word is answered with "off" and neither
  recorded nor given to the model (`Bot::set_requests_off`). The setting never connects makiba.
- The day's limit (`Receiver::a_day`) counts the `request` events `calling` since the local day began, each
  of a request, but for one with a `dismissed` or an `unknown not_started` after it, in the transaction that
  writes `calling`, with the time read inside it. So never write `calling` elsewhere, and write these two
  after it only when nothing started.
- A press asks first whether its request was pressed, then whether its button is the newest. A row that is
  not there, does not read or is of another request says "not known", never "nothing was handed over". A
  button's name is `<of the request>.<of the send>`: the first part shows a number used again.
- A request is never an approval and never an answer to makiba. The text shown is the text handed over,
  byte for byte: whole in every state of the card (`layout::request::fits_whole`) or no card.
- One press, ever: no state leads back to `offered`, whatever failed. Nothing is handed over twice by
  kureha itself; an end that is not known is told, not tried again.
- What became of it (kureha#381, `tests/request_followed.rs`): `Bot::read_screen` gives each good read's list
  of requests to `src/gate/request_news.rs`, which names no makiba. It moves `unknown` to `held` and a held
  row through its steps in `why` (`late`, `taken`, `ended`), only forward, and drops a read that began before
  the kept one. `told_at` is of the DM of the state the row is in (`unknown`, `held late`, `held ended`):
  every move by `request::go` empties it, but for a repeat's start, and `request::back` leaves it. A read
  moves no `calling` row, so whatever takes one out of `calling` calls `request_news::seen_already`.
- Names of Issues and the secretary's reason are kept in memory alone, in a type with no `Debug`: in no
  column, event, log line or prompt. "No Issue" and "the answer is gone" are said only of a list that reads,
  "not taken yet" only while the newest list says that it waits.
- The one further press belongs to an end that is not known: the same bytes under the same key, for a
  receiver that `takes_once`. Each such end has its own name, so one of two presses starts. There 2 and
  4 are `Outcome::Silent`, which says nothing of the earlier hand-over, and 5 is refused.
- A stop ends every `offered` row in `EventLog::gate_closed`'s transaction, and a resume does it again in
  `gate_opened`'s, for a stop that could not be written. Message and press are held to the stops counted
  as they arrived; the comparison, the write and `Receiver::start` are in one hold of `gate_op`, in a
  task that a stop does not abort. `Waiting::finish` is outside it: a stop never waits for the receiver.
- `Bot::request_loop` is the only sender and editor of the cards: it makes Discord show what the row says
  (`drawn`), sends nothing at a closed gate, and edits there too. A card can come twice; only the newest
  one's name works.
- The text is in `request.text` alone, the key in `request.key` alone: in no event, log line, `utterance`
  or prompt. That of a message without the word stands in the talk too, as any message.
- `kureha forget --before` empties the texts of the requests made before the time
  (`request::forget_before`, in a transaction of its own after `store::forget_all_before`), and the
  hourly expiry those `KUREHA_BODY_DAYS` after `state_at` (`request::expire`) (kureha#374). `text = ''` is
  the one sign of it. Row, key and events stay; the event is `request_emptied`, not a new state. An
  `offered` row becomes `dismissed erased` in the same transaction. A `calling` row is left: the erasure
  and the press each take the write lock first, so one is wholly before the other, also across processes.
  Only `request_loop` turns a `calling` row of an earlier run into `unknown` and takes an erased text off
  its card, so `kureha bot` runs it at every start, also with no receiver.
- That an erased text leaves its card holds for one bot on a record. It never leaves a card whose
  `message_id` was not recorded, nor the DM of an unknown end; the answer of the forget names both.

## What the person decided (kureha#355)

- `src/gate/decision.rs` (`bot::decision`) alone writes the tables `decision`, `decision_source` and
  `decision_replace`. A DM that begins with `決めた：` or `決定：` is recorded, one model call (`decision`, 60 s)
  drafts the parts, and a card shows all of them. No table has a column for makiba, and nothing here names it.
- The text columns are written by the one INSERT and afterwards only emptied (`empty`): never add an
  UPDATE of a text. Only `press` writes `confirmed` and `replaced`. The AI's answer is refused with any key
  beyond its six; `replaces` alone may be left out.
- No model is asked unless the message and every turn handed with it have their rows
  (`history::record_all_handed`): the source rows are these turns, by id and time. The INSERT looks once
  more that each is there with the same words.
- The look at the stops right before the INSERT, under `gate_op`, is the moment the draft is taken. Unlike
  a request's card, a stop ends no card, and a press counts at a closed gate: it hands nothing out.
- `Bot::decision_loop` is the only sender and editor. `drawn` is the state the card shows. `adrift` counts
  the sends whose message is not known, written before the call, and a known card that no edit can change
  while its row has a text (`form` `stuck`), until one does. `failed_since` is when an edit began to
  fail, so a restart does not begin the 24 hours anew. `owed` is the one DM still to be sent: `refused` (the
  first card was refused for good; the row is `declined`) or `left` (a card may still show words). A
  `forgotten` row is deleted once its card is empty or that DM went out. `owed` is cleared after Discord
  took the DM, so the DM is never lost, and can come twice when kureha ends, or cannot write, in between.
- `store::forget_talk`, which `kureha forget --before` calls (`forget_all_before` is the same for a caller
  that shows the person nothing), takes every decision with a source from before the time. When a confirmed
  one is among them it deletes nothing (`store::Before::Asks`) unless it is given the code of exactly the
  confirmed ones, worked out again under its write lock (`decision::reached`). Whatever else comes to go
  along with a forget extends this one mechanism.
- `decision_source` also has a row (`decision`) for each decision whose words were in the call that drafted
  it: those handed over, those that these were drafted from, and those that the answers in its conversation
  name. The INSERT looks once more that each has its text.

### A new decision in the place of an old one (kureha#455)

- The call that drafts a decision is handed those in force that the search finds (`decision_answer::For`),
  and may name one. That alone replaces nothing: it writes a row of `decision_replace` whose `pressed_at` is
  null, which is what the card asks. Whoever asks what replaced a decision reads rows with `pressed_at` only.
- `press` writes `confirmed`, `replaced` and `pressed_at` in one transaction, only for a card that showed both
  whole (`layout::decision::asking`), and only while the old one is in force and the new one has not ended,
  on the person's day as the press arrived. Otherwise, also for `両方残す`, the card is made anew
  (`made_anew`): a new button name and an empty `drawn`. What comes back from Discord for a card with the name
  from before (`settle`, `decision_refused`, `not_adrift`) must not touch the one made anew.
- A `replaced` decision keeps its text and is never in force again. A forget of the new one leaves the row of
  `decision_replace`; a forget of the old one takes it away; one in the middle joins nothing. Each place that
  lists the states with a text names `replaced` too.
- In the search a replaced decision gives its place to the last one after it that has its text
  (`last_with_text`). The prompt and the frame say what a decision replaced, and that one is out of force, out
  of the rows, and never with the text of the older one.
- A card that asked shows the words of the old one too. So `empty` marks (`owed` `left`), at a forget of it,
  each later decision whose card kureha cannot change or has not yet; the loop tells of it also while the
  edit still fails.

### A question answered from the decisions (kureha#453)

- `src/gate/decision_answer.rs` (`bot::decision_answer`) searches for each talk message, in memory, by
  character pairs; the end day is judged first, and each decision found is handed over whole. The model
  proposes one line, `<word> decision {"used":…}`; the program alone writes the frame beneath the answer
  (`layout::said::decisions`), out of the rows. Never let the model write a source or a state, and never
  make a line that is missing or wrong into "not found": all that was handed is listed instead. Any other
  line with the word makes it unsure too, but for a whole one of `remind` or `request`: never a list of
  misspellings.
- An answer and the frames beneath it are queued in one step (`Outbox::enqueue_answer`), and no frame is
  sent once a part of its answer failed: a frame alone would speak of the answer above it.
- `decision_handed` holds, for each recorded answer, the numbers of the decisions whose words may be in it:
  those handed over, and those that the answers in its conversation name. It is written in the answer's own
  transaction (`history::record_answer`), which looks once more that each is still kept; otherwise the
  answer is sent, told of and not recorded. An answer is recorded only with its list, and
  `decision_handed` rows go with their answer (`drop_left`).
- Emptying a decision (`decision::empty`), by a forget or by `残さない`, deletes every answer that names it. A
  forget that would reach other confirmed decisions through such answers deletes nothing until the person
  chose `--and-those` or `--keep-those` with the code (`decision::reached`).
- A call is written down as handed over for every decision whose words may be in its prompt
  (`decision_answer::handed_over`), not only for those found: the answer or the decision that its words
  came through can be gone before a forget counts the calls.

## A record that was put back (kureha#460)

- An older copy of the record gives numbers out again and has forgotten what was pressed since. So the
  record has a life, a random name in its newest `record_put_back` event (`src/gate/life.rs`, `bot::life`).
  `Lived`, below `Bounded`, puts it on every button but stop as `~<life>`, and `Bot::handle` refuses every
  other press with `Text::OldButton` before a module sees it. A new kind of button needs nothing for this.
  A new call of `Discord` that carries a button does: `Lived` must write it out, since a default of the
  trait would go round it.
- `<record>.mark` tells a restart from an older record. To mark is an event `record_marked` with a random
  name, then the file with that name and the record's inode and birth time. Only the bot marks: at its
  start, and in each daily copy before the copy has its name. Any other copy that kureha comes to make of
  its record while it runs marks as well, at the same point. The start compares with the NEWEST such event:
  an older one can stand in a record that was used at another path.
- What cannot be told counts as put back: no mark, one that does not read as expected, a kill between the
  two writes. A mark that cannot be read or written at all ends the start, and so does anything in its
  place that is no mark of kureha. A plain file of at most 200 bytes there that begins as a mark does, or
  is empty or holds only a beginning of that word, counts as a mark a kill cut off and may be replaced
  (`life::read_mark`); anything else is never replaced.
- An edit of a message from before (its id is not above the one in the event) gets `~before`, which no
  press passes with. A table with a new `message_id` column is added to `life::highest_message`.
- That start also takes the receipts and cards of the waiting reminders as not sent (`remind::renew`), so
  each comes once more with a button that works. A deletion that can still be taken back is offered in
  the list of the reminders instead (kureha#493).
- It holds everything that would go out without a new act of the person (`src/gate/put_back.rs`,
  `bot::put_back`, kureha#475), in the transaction of `record_put_back`: every waiting send is cancelled
  (`put_back`), every approval that could still lead to a send is revoked, and the gate is closed as a stop
  closes it. An approval whose send went, may have gone, or was cancelled by the person or a stop stays: the
  gate never numbers it again, and its draft must not look as if it waited. Unlike a stop it leaves the
  cards of requests to the resume, and until then no card whose words a forget takes off is edited to show
  words (`put_back::holds`): they may be forgotten ones. A new kind of such a card asks it too. New work that goes out by
  itself from what the record holds is ended there too.
- Only a record that is plainly new starts open (`put_back::is_new`): no mark, no run before this one,
  nothing of the person in it. A doubt closes the gate.
- The person is told with one DM, past the closed gate, tried again until Discord took it
  (`record_put_back_held`, then `record_put_back_told`). It can come after the reply to a resume, so it never
  says how the gate stands now.
- After it each draft that waits is shown once more: `approval::unoffered` counts only a DM accepted since
  the newest `record_put_back`. `approval::run` hands them over once the gate is open, and only drafts from
  before the run, since `draft_matters` offers a later one itself.
- A custom id has 100 characters with these 21; `fits_sent` counts them in a list's bytes. No id of a
  button holds a `~` of its own.
- `tests/put_back.rs` presses a button of every kind after each way of putting a copy back. A new kind
  goes into its `every_kind`. `tests/put_back_approvals.rs` holds what such a start cancels, revokes, tells
  and shows again.

## What was said in the DM

- A bot with an event log writes each DM it answers to the `utterance` table (`id`, `at`, `who`
  `person|kureha`, `body`, and `stopped`), both sides by the program (`src/bot/history.rs`); the
  model child never sees the database. The prompt is built by the program: the last
  `KUREHA_HISTORY_TURNS` turns (default 10) within `KUREHA_HISTORY_CHARS` characters of body
  (default 4000), oldest first, then the new message; with no earlier turn it is the message
  alone. A turn that does not fit ends the walk back, so the kept turns are never a gappy pick.
- A message at a closed gate is answered "closed" and not recorded. An answer a stop ended (the
  model call stopped, or the work task aborted) is a `kureha` row with `stopped` set and an empty
  body; the prompt shows it as "stopped before it answered". A failed or capped call records no
  kureha row.
- The `kureha` row of an answer is written by the outbox's sender once Discord accepted every part
  of it (`history::Delivery`). An answer cancelled in the queue (a stop, a closed gate) is recorded
  as stopped; one Discord refused leaves no row, also when some parts had gone out.
- A `kureha` row, stopped or not, is written only while the row of the message it answers is still
  there (same id and time; the look and the write are one transaction), so an answer forgotten
  meanwhile does not bring the words back. It is still sent; the log says it was not recorded. A
  message that could not be recorded gets no `kureha` row either. The same holds when a decision that the
  answer may hold was forgotten meanwhile (kureha#453).
- `kureha forget --before <RFC 3339 time>` deletes the rows said before that time and writes one
  `forget` event (`count=<n> before=<time>`) in the same transaction. The event's `before` is read
  again by `about_you_ask::forget_waiting`.

## A stop and a call of the model (kureha#483)

- **Work that asks the model says when it began** (`Began`): a message as it arrived, with the count that
  `Bot::handle` made, and a timer's work as its pass starts (`Inner::timer_began`). `Inner::ask_model` and
  `Inner::ask_about_mail` take it, and `Children` compares it under the lock that a stop takes, right
  before the child would start. Once a stop came since, no child starts, also when a resume followed.
- Never count again further down: `tests/stop_count_at_arrival.rs` names where a timer's work begins, and a
  new one goes into its list.
- The same look comes first in both functions, so such work is not counted against a cap. A stop between that
  look and the start costs one of the day's calls and its price, at most.
- From the second look on the call runs: a stop then kills its child, which may have read the prompt.
- **What such work has ready is queued with the same `Began`** (`outbox::Hold::Work`, kureha#487), compared
  under the queue's lock, which a stop's cancel takes. Once a stop came since, nothing is queued, also when
  a resume followed. A new caller that queues after a model call passes it too; `Hold::Gate`, the look at
  the gate alone, is for what asked no model.
- A row that a replay would send is held as it is written: the list of new entries is rolled back and
  announced by the next read, a draft's refusal is written `dropped`. `queued_notices_dropped` takes the
  write lock before it looks, so a stop finds a row that was just being written.
- A stop is counted in `Bot::handle` before anything that can wait, the clock included. Put nothing before it
  there but the look at who sent it and whether its button is of this record.
- **A question that a stop left unanswered is told so, once** (kureha#488, `stop::Question`). It goes along
  with the work on a talk message and then with the reply in the outbox (`history::Delivery`), and is
  settled when the first part has reached Discord or was refused. Dropped before that once a stop came, it
  has one DM sent (`talk_stopped`), past the outbox and behind the reply to the stop. So what replies to a
  talk message takes the question with it, and what ends such work with no stop settles it. What may be a
  PIN is never asked for again.
- The word is not kept: one that Discord does not take, or that the end of the process meets, is lost, as the
  reply to the stop is. A request to be reminded has a word of its own in its place (`remind::hear`).

## The money caps

- `bot::money::Priced` (`src/bot/money.rs`) wraps the model. Before each call it works out the
  call's cost and, in one transaction, adds it to the `spend` table if the day's and the month's
  spend (local day and month, `KUREHA_TIME_ZONE`) plus it stay within the caps. A call whose cost
  is unknown (no model name, no price for it, a price in another currency than the caps', a
  setting missing) or that would pass a cap does not run: it fails like a failed model call and
  writes a `money_call_refused` event. A cap refusal also queues one notice per cap and period
  (`money_cap_told` event, ref `day@<date>#<notice id>` or `month@<YYYY-MM>#<notice id>`);
  `Bot::money_loop` alone sends it, looking every 30 s, and the announcer's replay at start leaves
  it out (`store::queued_notices`). The loop hands a notice to the outbox once per run; one still
  `queued` at the next start is handed over again then.
- Settings, read at start: `KUREHA_MONEY_CURRENCY`, `KUREHA_MONEY_CAP_DAY`,
  `KUREHA_MONEY_CAP_MONTH` (decimal amounts such as `5.00`, at most 6 decimals), `KUREHA_MODEL_NAME`
  and `KUREHA_MODEL_PRICES` (JSON: model name to `{"currency": "USD", "per_call": "0.02"}`, a price
  per call). None has a default: without them every model call is refused, so they must be set
  before an upgrade. The caps are copied into the `money_cap` table.
- `kureha spend` prints the spend of the day and the month, with the caps, from the record.

## The morning list and the day's cap

- A new entry is told at once (the pending DM); every later reminder is batched. At each list time
  (`KUREHA_LIST_TIMES`, `HH:MM` separated by commas, in `KUREHA_TIME_ZONE`; default `09:00`)
  `Bot::morning_loop` (`src/bot/morning.rs`) reads makiba and sends one DM listing what is pending
  and not put off (no `waiting` promise), ranked as `kureha order` ranks it, with the put-off
  buttons. With nothing to list it sends nothing. Each list time of a day is a `list_slot` row,
  written when the slot was dealt with (listed, empty or capped), so a restart does not send it
  again; a read or a DM that fails leaves the slot open for the next wake. A list time that
  passed while the bot was down is dealt with at the start, only the latest one of that day.
- The day's cap of non-urgent notices is `KUREHA_NON_URGENT_CAP` (default 3 a local day). Morning
  lists, the returns of put-off entries and the partner's own notices (`src/bot/notice.rs`, counted
  from their `notice_queued` events) count; new-entry DMs and health DMs do not. A notice
  that would pass the cap is not queued and is a `capped` event (`morning-list@<slot>` or
  `promise-dm@<time>`); a capped return's promise is still `returned`, so the entry is in the
  next morning list. The count is read in the same transaction that queues the notice
  (`store.rs`: `queue_morning`, `return_due`).
- The list names the open reminders first (kureha#375, `remind::listed`), whatever is connected or can
  be read. One whose DM goes out at the list time itself stands in the next list, whichever loop is
  first. A list that names a reminder is queued past the cap, whole; one of reminders alone
  (`reminder_listed.alone`) is not counted. `store::queue_list` looks at them again in its transaction:
  when anything changed it writes nothing (`Morning::Forgotten`), and the next wake makes the list again.

## "About you" rows

- The partner proposes through `about_you::read_proposals` / `propose_all` (`src/about_you.rs`): one
  field (`body`), any other refuses the output. A proposal is stored `proposed`, by `ai`, with no
  confirmation date. A row becomes `confirmed` (with its date) only by a `POST /confirm` from a
  loopback peer on the about-you page, carrying the one-time nonce of the form drawn for that row;
  the page itself opens with a one-time token `kureha bot` sends in the DM at start, only when a
  row in state `proposed` or `confirmed` exists (otherwise no DM). `prompt_section` (and
  `prompt_rows`, which also gives the rows' ids) is the only reader for a prompt and reads
  confirmed rows alone.
- The bot asks for proposals (`src/bot/about_you_ask.rs`, kureha#142): a pass started by
  `about_you::run` once the page listens, at start and every 30 minutes. It calls the model at most
  once a local day (`KUREHA_TIME_ZONE`), only while the gate is open, fewer than 10 rows are
  `proposed`, and the person said something after the cursor. Handed: the person's own utterances
  (`who = 'person'`, not stopped) after the cursor, oldest first, at most 20 and 4000 characters,
  and the confirmed rows; never `proposed` rows, kureha's answers or mail. One `handover` row per
  row handed (`utterance` or `about_you`) and the day's slot (`about_you_handed` event) are written
  in one transaction before the call, so a restart during the call does not call again that day.
  The call goes through `Inner::ask_model` (gate, day's call cap, `money::Priced`).
- The answer is read through `read_proposals`, at most 3 items, else refused whole
  (`about_you_asked` with `outcome=unreadable`); each body is stored `proposed` by `ai`, one the
  table already holds dropped. `about_you_asked` carries the cursor (`upto_at`, `upto_id`); a
  failed or refused call writes `about_you_failed` and leaves the cursor, so the same utterances
  are handed again on a later day. Only when a pass stored a proposal, one DM with a fresh page
  link: `「あなたについて」に、確認待ちの項目が{n}件あります（…）：{url}` (not counted in the
  day's cap of non-urgent notices).
- `kureha forget --before` empties a `proposed` row (`body = ''`, state `rejected`, an
  `about_you_emptied` event) unless every message of its call is provably still there
  (`about_you_ask::forget_waiting`, in `store::forget_all_before`'s transaction, kureha#383).
  `confirmed` and `replaced` rows stay. The call is found by the one time a pass writes as
  `handover.at`, `about_you.proposed_at` and the time of `about_you_asked`: keep the three the same. The
  row is not deleted: its id would be given again, and a form the page drew before would confirm the
  later row.
- The DM answer's prompt starts with `prompt_section`'s text (`About the person (confirmed by
  the person):` and `- <body>` per confirmed row) and a blank line when a row is confirmed; with
  none it is as before. The rows are read and one `handover` row each written in one
  transaction; a failure leaves the section out. No other prompt carries the rows.
- The DM prompt's turns (kureha#181): `history::record_person` writes one `handover` row
  (`source_table` `utterance`, `source_id` the turn's id) for each turn the prompt carries, the new
  message included (a stopped answer carries no text, so it has none), in one transaction before
  the prompt is used. On a failure the earlier turns are left out and only the new message's row is
  tried again. The page's delete of a row lists that row's `handover` rows and says kureha cannot
  take back what a provider already received (the rows stay). `utterance` and `about_you` ids are
  reused after a delete, so any code that deletes such a row calls `forget::rows_gone` in the same
  transaction (`handover.row_state` 1), and `forget::handed_of`, called before that, leaves those
  handovers out. No time is compared for the others, save one written before the column was
  (`row_state` null): dated before the row's `at` / `confirmed_at`, it is listed as not certain
  (kureha#451).

## Forgetting a source row

- `kureha forget --source <source> --ref <ref>` (`src/forget.rs`) deletes every version of that
  `source_observation` row of the one account, and what was derived from it (the matters that name
  it, their drafts and approvals, their track-record rows), and keeps one `deleted` row per
  version (so the connector does not read it in again), all in one transaction: a failure
  deletes nothing and the answer says so. `handover` rows stay, and the answer lists them (which
  provider, which model, when, how many rows) and says kureha cannot delete what a provider
  already received. `send` rows (no mail content) stay. `forget --before` (utterances) lists the
  `utterance` handovers of the rows it deletes the same way (kureha#181).
  The handover rows are written by `bot::draft::hand_over`; any later code that sends rows to a
  model must write one per row the same way, or forget cannot list it.
- The content a draft was shown and approved against (`approval_shown`) is deleted too, through
  `approval::forget_shown` and `approval::delete_for_drafts` (only the approval module writes
  those tables); the `event` log is never changed, its approval events hold ids only.
- `matter`, `draft` and `approval` have AUTOINCREMENT ids (the migration after #149's, rebuilt
  by `store::add_autoincrement`), because a send names its approval and the draft events name
  `matter@<id>`: an id of a forgotten row is never given to a later row.
- An answer that arrives after a forget (kureha#190): the transaction that stores it asks
  `forget::any_forgotten` about every `source_observation` row handed to the call, and stores
  nothing when one was forgotten. So a draft (`Refused::SourceForgotten`; also when its matter is
  gone) and a needs-reply judgement are neither stored nor recorded as a refusal, the person is
  told nothing, and the next pass asks again about what is left. Later code that stores a model's
  answer about such rows does the same.
- Which rows a draft was written from (kureha#193): `bot::draft::store` writes one `draft_source`
  row per `source_observation` row handed, in the transaction of the draft's insert; only
  `forget::forget` deletes them, with the draft. Forget deletes a draft of another mail that has
  such a row for the forgotten mail while it has no approval, and keeps an approved one; the
  answer shows both counts. A draft stored before the table has no row, so it stays, and the answer
  counts those of the same thread. Later code that stores a draft writes its rows the same way.
- The claims a draft makes (kureha#195): the table `draft_claim` (`account`, `draft_id`, `claim`,
  `value`, `source_observation_id`; `account` in no key or index). Only `bot::draft::store` writes
  it, in the transaction of the draft's insert (kureha#177). Only `forget::forget`
  deletes rows, in the one loop that deletes a draft, so every path does (`forget --source`, the
  drafts of a forgotten method, the drafts of another mail written from the forgotten one); an
  approved draft stays with its claims. `value` can hold what a mail said. Later code that deletes
  a draft deletes its claims too.
- The `notice` rows that can hold text of a mail (kureha#205, `forget::forget_notices`):
  - A gate offer (`send_offered`). Its DM carries the checks' reasons, which can quote any mail the
    draft was written from or the reply sent before it; its row never does (`gate::GateText`): it
    keeps the checks' names, the recipients and the subject. Forget empties the row of an offer of
    a deleted draft.
  - A refused draft (`draft_told`) holds the subject. Forget empties the row of a deleted matter.
  - A morning list holds the subjects and senders of several mails, with no record of which, so
    forget empties every one, also those sent. A sent one keeps its row and its `list_slot` row
    (it is not made again); it is gone from the page's "told today", and its put-off buttons are no
    longer taken off (`store::gone_buttons`): a press for an entry that is gone says so and writes
    nothing. A list whose mail was read before a forget is not written (`Morning::Forgotten`).
  - Forget drops and empties every offer and morning list still `queued`, and a queued refusal of
    a deleted matter. The outbox's sender sends a notice only while its row is `queued`, asked
    right before Discord. The gate offers a live approval again, and with its `list_slot` row gone
    today's list is made again. A new notice that can hold text of a mail is handled there too.
  - The others hold no mail text: pending lists, returns and the partner's notices are made from
    makiba's entries, the money caps, the gate's cancel buttons and outcomes, and the checks not in
    use from fixed words, numbers and names.
- Known limits: a backup made before the forget still holds the row (the answer says so); a DM
  already sent, or being sent at the forget, stays in the chat; the DM that shows a draft
  (`approval::offer`) has no row, so one waiting in the outbox's memory at the forget still goes
  out. The usage line of `kureha` does not name `forget --source`.

## The delegation ladder (kureha#108)

- `src/bot/ladder.rs` computes each kind's step (`show_only`, `delayed`, `delegated`; no
  `kind_stage` row means `show_only`) and is the only file that writes `kind_stage`
  (`tests/ladder.rs` holds it). `track::record` calls `ladder::settle` in the approval's
  transaction; the bot calls `ladder::on_start` once at its start.
- A kind rises one step after `RISE_AFTER` unedited samples in a row at its current step. Edits
  under `show_only` and `delayed` only end the run. Under `delegated`, one send in
  `PULL_BACK_EVERY` is to be pulled back (`pull_back_due`; nothing sends by the ladder yet, so
  nothing calls it), and an edit on such a sample (a track row with stage `delegated`) drops the
  kind one step.
- A changed `KUREHA_MODEL` command drops every delegated kind one step; a changed set of approved
  methods drops a delegated kind that uses them. What was last seen is kept as `ladder_*` events.
  While an absence row is current (`ladder::absent`) every kind acts at "show only"
  (`effective_stage`; the earned step is kept and returns when the absence ends, and samples shown
  meanwhile are recorded at "show only"). An irreversible kind (`is_irreversible`: a deletion)
  never rises and is approved on the screen every time.
- Until something sends by a step (kureha#187), every kind acts at "show only" (kureha#230):
  `ladder::on_start` writes one `ladder_held` event, and while it is there `ladder::shown_only`
  says so, as in an absence. The step is still computed and kept, up to "delayed": samples are
  recorded at "show only", which count for no higher step. A database on which the bot never
  started has no hold. Only the change that sends by a step lifts it.

## Methods (kureha#109)

- `src/bot/methods.rs` holds the whole life of a `method` row (`name` is the kind's key, one
  version after another). The draft executor writes a reply with `methods::select`: the newest
  `approved` version of the kind computed before the draft exists (a reply to the thread's own
  party, no attachment, no link). It goes into the prompt, `draft.method_id` names it and a
  `handover` row (`method`) records it; with none the prompt is as before.
- `Bot::method_pass` (at start and every 30 minutes, gate open) asks the model for the next
  version when at least `MIN_EDITS` (3, the person's first value) drafts of that
  kind were edited by the person at their latest approval and no kept version was learned from
  them. At most one call a local day; none while a candidate waits. Handed: up to 10 drafts with
  the approved text, the edit amount and the send's state, and the version in use; one `handover`
  row each (`draft`, `approval`, `method`). The answer has two fields (`summary`, `steps`);
  another field refuses it whole. The row is stored `proposed`; the `method_proposed` event names
  the drafts and the version it was made from, by id only.
- A row becomes `approved` only by `POST /decide` of the methods page (loopback peer, host and
  origin, one-time page token, one-time nonce of the form that showed it), for the ticked
  candidates, all or none. The program counts each one's edits again there and approves none
  below `MIN_EDITS`. The version in use before is `retired`, and `ladder::methods_changed` runs
  in the same transaction. The page also declines. The link comes by DM when a candidate is
  stored, and, while one waits, at start and on the page word (`画面`).
- `forget --source` empties (body and summary) and retires every version learned from a draft of
  the mail, or made from such a version; the rows stay, so no id is used again. Drafts of other
  mails written with such a version (`draft.method_id`): one with an approval row (held or
  revoked) stays with it; one with none is deleted and the next draft pass writes it again. The
  answer shows both counts. An answer that arrives after such a forget is not kept: a candidate,
  or a draft written with an emptied version (`Refused::MethodForgotten`, neither recorded nor
  told).

## Every row carries its account

- Every table of the database has an `account` column (`tests/schema.rs` holds it). The tables
  made before kureha#86 got it as `NOT NULL DEFAULT 1`, so their writers, which name no account,
  write account 1, the one account there is (the `account` table). The tables kureha#86 added
  (`ACCOUNTS_SQL` in `src/store.rs`: matter, draft, approval, send, kind_stage, track_record,
  absence, method, about_you, connector_read, handover, money_cap, spend, deleted) have no
  default: a writer names the account. A later Issue that needs a table looks there before it adds
  a migration; `absence` is read (`bot::ladder`) and nothing in `src/` writes it yet.
- Keys such as `gate`'s single row, `present`'s `source_id` and `list_slot`'s `slot` are not yet
  per account; a second account widens them.

## The send gate

- `src/gate/gate.rs` (kureha#105, `bot::gate`) is the only way from an approved draft to a
  sender; no file of `src/` but it and `src/bot/sender.rs` names `DryRunSender` or `.deliver(`
  (`tests/gate.rs` holds it). Approving sends nothing: `gate::run` offers each live approval with
  no send by a DM with a "送る" button, and the press numbers the send (`gate::submit`).
- A send is numbered only while the gate row is open, once per approval, when `approval::live`
  says yes inside the numbering transaction, and when the kind the gate computes itself
  (`kind::kind_of`, from the approval's own body and recipients, the matter's kind and the `from`
  of the thread's rows) has no recipient outside the thread, no attachment and no link.
- The undo window (`gate::UNDO_WINDOW`, 5 minutes) runs from when Discord accepted a message
  carrying the send's "取り消す" button after the latest `start` event (a `send_shown` event, or a
  `send_control` notice's `sent_at`); a send never shown waits. At each start every waiting send
  gets its button again. A stop cancels every waiting send in `EventLog::gate_closed`'s
  transaction and counts them in the stop and resume replies.
- A press of "取り消す" or "返信不要にする" is written without waiting for Discord (kureha#305),
  since the window runs on meanwhile. Its acknowledgement goes beside the write with the stop's
  3 second limit (`stop::acknowledge`); when it is refused or not answered for, the reply goes to
  the DM, and a press that ran out of time is then answered too (`stop::answer_press`).
- A press of "送る" or "警告を承知で送る" numbers nothing once a stop has come since it arrived
  (kureha#309): at arrival it reads the count of the gate's closings, in one locked look with
  whether it is open, and the count of stops asked, and asks both again under the log's lock, so
  a resume lets no earlier press through. One that arrives after the resume goes by its id
  (`Stops::unless_late`). It waits for its acknowledgement for the same 3 seconds;
  past that it goes on, and the reply goes to the DM. A send it numbered then gets its button and
  its window from the control DM alone, and the late reply to the press has no button.
- Before the sender sees a send, its row is written `unknown`, with every check made again; only
  the sender's success makes it `sent`. An `unknown` row is never handed over again, and the
  person is told by a notice that names the send's number only (`send_told`).
- The checks (kureha#176, `src/gate/checked.rs`): `gate::judge` is the one judgement, asked by the
  offer, `submit` and the claim, and it runs the checks of the kind in `Checks::program()`
  that are admitted on the record's own past drafts, worked out again each time. Under "show
  only" a refused draft carries a warning and the button "警告を承知で送る", which sends over the
  checks that warning named (`check_warned` event) and no other; at a higher step the refusal is
  hard. A send a check cancels at the claim (`refused:check`) may be offered and numbered again.
  `check_refused` and `send_over_refusal` events (ids and the check's name only) give the numbers
  `kureha checks` prints: refusals, and false rejects (refused, then sent unchanged). A draft sent
  over a check's own refusal is not among the past drafts that check is tried on. A new path that
  decides on a send asks `judge`; a check whose rule changes takes a new name.
- The first check, `数字の出どころ` (kureha#177, `src/gate/claims.rs`), judges by the claims table the
  executor writes with the body: `claims`, one row per claim (`claim`, `value`, `message`), kept in
  `draft_claim`; a claim that names no mail handed is kept with `source_observation_id` 0. It
  refuses a claim whose value does not stand in the text of the mail it names, and any numeral of
  the body that is in no claim's value and that the person did not add to the draft themself. A
  number in kanji is not seen. It is tried only on past drafts that have a claims table
  (`Check::needs_claims`), so it comes into use once a draft with a claimed number was sent.
  `Mutator::ChangeNumber` changes a number to one that neither the claims nor the person's own
  numerals hold.
- The second check, `金額の出どころ` (kureha#178, `src/gate/amounts.rs`), is the amount check of the
  same kind. An amount is a numeral with a unit (`円`, `ドル`, `ユーロ`, `yen`, `JPY`, `USD`, `EUR`
  after it, or `¥`, `$`, `€` before it); `1万2000円` is read as `1万` and `2000円`, so only the
  second is one. Each amount of the body must stand as an amount in the text of a mail a claim names,
  and that claim's value must hold its numeral; the sources are `Claims` rows of kureha#177, none of
  its own. An amount the person typed (its numeral is in `Claims::by_person`) passes. It is tried
  only on past drafts that have a claims table and an amount (`Check::needs_amount`); with none it
  is `NotAdmitted::NoPastAmounts`, which kureha#198 tells. `Mutator::ChangeNumber` changes the first
  amount's number when the body has one. A check for a reply that quotes what the request did not ask
  about is not built: code cannot read what was asked (kureha#215 holds a narrower one).
- A check of the list that is not admitted stops nothing, so the person is told (kureha#198,
  `checked::tell_unused`): `gate::run` looks after its first pass and then every 5 minutes, and a
  DM goes once per check and reason (`NotAdmitted::code`), and once when the check is in use again,
  which starts over. A check that lands in use is not told. What was told is the `check_told` events
  (ref `check@<name>`, detail `state=<in-use|code> notice=<id>`) whose notice is `queued` or `sent`;
  one a stop or a restart dropped is told again if it is still due, and while one is queued nothing
  more is written for that check. The DM never holds the check's own text, which can quote a mail.
- The limit: these protections stop data being carried out through new channels (new recipients,
  attachments, links); they do not stop text in a mail from steering what the AI writes.
