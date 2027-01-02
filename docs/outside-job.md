# The first job that kureha hands outside and gets back

Status: approved by the person on 2026-12-25 (kureha#311). NOT a description of what is built: when
this was written, none of it was. It rests on the decision of the same day that kureha is the
go-between (`docs/design-concept.md`, "Decided", kureha#314): work that takes long or needs outside
tools is done outside and comes back through kureha.

The person's yes came with three conditions, which are worked in below:

- Every limit and rough figure of a job's time and money is a setting from outside, never written into
  the code (section 7, which also names what stays fixed).
- A finished job counts in the month with what it really cost (section 7).
- The month starts at 30 USD.

Changed on the same day (kureha#332): a wrong or missing limit turns off look-ups alone, and the rest of
kureha goes on (section 7, "When look-ups are off").

Changed on the same day (kureha#336), as the person approved it with the design of shirabe (Issue 1 of
`suisya-systems/shirabe`): `desk ask` and `desk answer` carry the desk's folder F beside its name D, and
the forms of the two programs' interface are made exact (section 4).

Changed on 2026-12-31 (kureha#508): the person set when a first trial begins, and the order in which
the rest is built (section 14, "The first trial, and the order after it").

"The desk" is the outside system. The program is shirabe, in the repository `suisya-systems/shirabe`.
`desk` in a command below stands for what `KUREHA_DESK` holds.

## 1. In short

- **First job:** look into something the person asks for in the DM and return one page with its
  sources.
- **Where:** a new public repository, a small resident program on the same machine as kureha, run by
  its own service and holding its own model key.
- **How the two talk:** kureha runs the desk's command, as it runs `makiba` today. kureha always asks;
  the desk never calls kureha. No port is opened, and kureha gets no wider network.
- **What goes out:** the text the person typed after `調べて：`, shown whole on a card, and nothing
  else, after a press on that card; later, in the same way, the person's answer to a question of the
  desk. kureha adds no mail, no earlier turn, no "about you".
- **What comes back:** text from outside. It is shown to the person and goes into no model of kureha's,
  no conversation record, no approval.

## 2. Why this job goes first

| Job | Worth | Risk | Needs | Size |
| --- | --- | --- | --- | --- |
| **A. Look into a question, one page back** | Often useful, from the first one; easy to judge by reading | The text reaches a model provider, a search service and possibly sites. A wrong page misleads, but does nothing by itself | A model with web search. No material of the person's | Medium |
| B. Sum up a long thread or an attachment | High on some days | High: it must carry mail text, also that of other people. Attachments are handed to nobody today (`src/bot/mail_text.rs`) | A, plus choosing and showing mail rows, attachment reading, forget by mail | Large |
| C. Write a document from notes | Highest for each one | Medium: the notes are the person's; several rounds of correction | Files in and out, formats, versions, a place to edit | Largest |
| D. Watch a page and tell when it changes | Steady but small | Low | A schedule. It never ends, so "comes back" is unclear | Small to medium |
| E. Ask makiba for development | High | High: kureha would write to makiba, beyond the answers it passes on today | Changes at makiba (section 13) | Unknown |

A was chosen. It alone proves going out and coming back without first solving which private text may
leave. It ends, its result is read in a minute, and a bad result harms nothing by itself. The sizes
are judgments.

What another job would change: **B** needs a card that shows each mail row, an approval bound to each
row and version, and a `forget --source` that finds the job; the desk would then get no web access,
since private mail and outside pages in one model call is what the provider's page warns of. **C** has
a result with versions and several rounds of questions. **D** never ends, so it needs its own rule for
cost and telling. **E** is section 13.

## 3. Where the desk lives

| Place | For | Against |
| --- | --- | --- |
| **New repository** | Its key, web access and libraries stay out of kureha. It can be stopped, replaced or removed alone. No test of kureha's is loosened | One more repository, service and set-up |
| A second program in kureha's repository | One place, shared code | kureha's tests hold that the crate has no way to send and a fixed list of dependencies (`tests/sender.rs`). That guard would have to be narrowed to one crate of a workspace |
| makiba's repository | A resident program is there | makiba is for development; the decision says documents are a system apart from kureha |

The new repository was chosen: `suisya-systems/shirabe`. The contract below would be the same in each
place.

The desk is resident with a service of its own. A worker started by kureha's call would not do: kureha
kills the whole process group of each command it runs once that command ends
(`src/gate/deadline_run.rs`, `Run::finish`).

## 4. The contract, for this one job

`KUREHA_DESK` holds the command as a JSON array, as `KUREHA_MODEL` does (`src/bot/config.rs`). Unset,
or set to nothing, `調べて：` is an ordinary message, as today. A value that cannot be read turns look-ups
off (section 7).

| Command | stdin | What it does |
| --- | --- | --- |
| `desk who` | none | Prints D, F and the desk's own ceilings (`most`: minutes, cost, currency, wait hours) |
| `desk ask --desk D --folder F --key K --minutes M --cost C --currency CUR --wait-hours W` | the request | Writes the job down with these limits, then answers. Another desk or folder, then a limit above a ceiling or another currency, is refused before stdin is read. The same key with the same bytes and limits is the same job; with others it is refused |
| `desk show --desk D --key K` | none | Prints the job's state. Changes nothing |
| `desk answer --desk D --folder F --key K --question Q` | the answer | Answers question Q once. Another desk or folder is refused before stdin is read. The same bytes again change nothing and are answered as taken; others are refused |
| `desk cancel --desk D --key K` | none | Ends the job. An ended job stays as it ended. A key the desk does not know is written down as cancelled, so an `ask` that arrives late is refused |
| `desk forget --desk D --key K` | none | Ends the job if it runs and deletes its texts. Of the job it keeps the key, `taken`, `answered`, `worked_seconds`, `cost` and `cost_final`. Also for a key it does not know. A late `ask` is refused |

- An answer is `{"interface": 1, "desk": D, "folder": F, "job": {...}}`; for `who`, `most` stands in
  place of `job`. kureha reads interface 1 only. `job` holds:
  - always there:
    - `state`: `waiting`, `working`, `question`, `done`, `failed`, `cancelled`, `forgotten` or `none`;
    - `taken`: whether an `ask` with this key was ever accepted;
    - `answered`: the id of the question whose answer was taken, `null` when none was; an id stays
      whatever becomes of the job;
    - `worked_seconds`: without the wait for the person;
    - `cost`: so far, in the job's currency, and `cost_final`: the job has ended and the desk will not
      change `cost` again;
    - `runner_seen_at`: when the desk's service was last alive, whatever job is shown, in whole seconds
      since 1970 (UTC); `null` when no service ever ran;
  - only where they apply: `question` (`id`, `text`), `page` and `reason` (`time`, `cost`,
    `provider_limit`, `interrupted`, `no_answer`, `error`).

  `cost`, and `most.cost` of `who`, is a JSON string holding a decimal amount with 2 to 6 decimals
  (`"0.00"`, `"1.25"`, `"0.000001"`), never negative. A `cost` that is negative or no such amount makes
  the whole answer a failed read.
- **A key with no job.** For a key the desk does not know, `show` says `state` `none`, `taken` false,
  `answered` `null`, `worked_seconds` 0, `cost` `"0.00"` and `cost_final` false, since an `ask` may still
  come. It never says so of a key in its record: if that key's file cannot be read, the command fails.
  For a key it closed by a cancel or a forget and never took a job for, the desk says `taken` false,
  `cost` `"0.00"` and `cost_final`.
- A refusal is `{"interface": 1, "desk": D, "folder": F, "refused": R}`, R one of `limit` (over a
  ceiling of the desk, or another currency), `busy` (another job has not ended: `waiting`, `working` or
  `question`), `key` (known with other bytes or limits, or cancelled or forgotten), `question` (not the
  one that waits), `desk` (D is not this desk, or to `ask` and `answer` F is not its folder). `desk` and
  `folder` in a refusal are those of the desk that answers, not what it was given. A refusal says for
  certain that this call took nothing and wrote nothing. Any other answer to `ask` is ambiguous:
  "unknown".
- **The order of the checks in `ask`:** `desk` (D, then F), then `limit`, both before stdin is read.
  Then, under a lock: D and F again; a known key gives its job (same bytes and limits) or `key`; the
  ceilings again; `busy`; then the job is written. So the same `ask` sent again after a ceiling was
  lowered is refused as `limit`, although the job is known; `show` still tells what became of it.
- **Exit code:** 0 when a JSON object was printed, a refusal included; 1 when the command failed; 2 when
  the call is malformed. With 1 and 2 stdout is empty and stderr says why. An `ask` that fails so (exit 1)
  is ambiguous, while `refused` is printed only where nothing was written. A desk that refuses before it
  reads stdin may close the pipe while kureha still writes: an exit 0 with a printed refusal is that
  refusal, also when the write of the text failed.
- **Odd answers that are read** (decided by the person on 2026-12-26, kureha#390). A `failed` that carries a
  `page` is `failed`, and the page is dropped. A `question` whose `answered` is not `null` is a job under way;
  slice 13 decides from the desk's real output whether a question whose id stands in `answered` is told. A
  refusal `busy`, `key` or `limit` with the card's D and another F is that refusal. In each of them what
  kureha acts on is not in doubt, and a failed read would keep an ended or refused job under way.
- **The forms of the arguments.** `--cost` is digits, then optionally a point and 1 to 6 decimals (`1`,
  `1.00`, `0.25`), and is compared as an amount. `--minutes` and `--wait-hours` are whole numbers from 1.
  `--currency`, like `currency` in an answer, is three capital letters. D and K are each 32 lower-case
  hexadecimal digits (128 bits).
- K is random, made by kureha and written down **before** the call, so after a crash it can ask what
  became of it. K never appears in Discord or in a log.
- Texts go by stdin, never as an argument, since any program of the machine may list arguments.
- Each call has a 30 s deadline with its whole group killed. `Run` in
  `src/gate/deadline_run.rs` cannot be used as it is: it gives no stdin and reads both outputs without a bound (`read_to_end`). The desk's
  caller writes stdin on a thread of its own under the same deadline, and reads each output to
  256 KiB at most; one byte more ends the call as failed. The child's environment is `PATH`, `HOME`
  and `LANG` alone.
- **Which desk.** D is a random name the desk made with its record. A card keeps the command, D and F
  as they were when it was drawn. Every command but `who` carries D, and a desk with another D refuses
  it before it reads stdin or changes anything. The F a desk prints is the absolute path of the folder it
  really uses, with every link followed, taken anew at each call. A desk whose folder is itself a link
  stops, and its commands fail. `ask` and `answer`, the two that carry a text, carry F
  beside D as `--folder F`: F exactly as `who` printed it, which the desk compares byte for byte with the
  F this call would print. It refuses another F, as `desk`, before it reads stdin or changes anything; a
  call without `--folder` is malformed. So a desk that was moved after `who` gets no text either. `show`,
  `cancel` and `forget` carry D alone, so that a desk that was moved is still reached; they carry no
  text. kureha compares D and F in every answer. The
  refusal `desk` to an `ask` ends the row as `refused`, since that call took nothing; any other answer
  to an `ask` with another D is ambiguous ("unknown"). To every other command, an answer with another
  D, or the refusal `desk`, is a failed read: it says nothing about the job, so a cancel or a forget
  stays open until the desk that has the job confirms it; section 7 says when kureha then tries the
  command in the job's row. At the press kureha asks `desk who` first: with another D or F, or an F not
  refused to its model, nothing is handed over and the card says why. A desk that was moved keeps D and
  has another F: its running jobs can be followed, cancelled and forgotten, but it gets no text on an
  old card.
- **The desk's folder.** The desk keeps its key, its record and the files beside the record in one
  folder F, open to its owner alone. It makes no backups there or elsewhere. `KUREHA_DESK_DIR` names F
  to kureha. As the first act of each start, before any setting that may end it (kureha#341), kureha
  writes into its record the path as it was given and the folder it leads to with every link followed, if
  they are not there yet. Its log and `kureha doctor` then say, with one number, that the folder is known:
  no key goes into F before both do (`README.md`, "The outside program's folder"). Its model
  children are refused **every path ever written there**, as given and as followed now (so a link
  turned to another folder opens neither the old nor the new one), with all that is in it or made
  later, on Linux and macOS. So taking the setting away, or moving the desk, opens nothing. The proof at the start tries each.
  The person's command `kureha folders` alone takes a path written by mistake out again (kureha#342), and
  never one of a folder in which a text was handed over.
  When a folder cannot be kept from the model children (`KUREHA_DESK` set and no folder; a path that
  is not one; a folder too wide or with a name no rule can hold; a file in it with a name outside; one
  that cannot be listed; one the proof's child opens), kureha starts no model child in that run and
  hands nothing outside; all that needs no model goes on, and the DM and `kureha doctor` say why. The
  same holds for a folder written there before, also with both settings gone. The caller of slice 06
  asks the mark of such a run (`Children::no_model`) before each command that carries a text. A folder
  too wide, or with such a name, is not written down.
- No command lists jobs, takes a kind of job, or registers a kind. A second kind is a later design.

## 5. Asking, seeing and approving

1. The person writes a DM whose first line begins with `調べて：` (or `調べて:`, or is `調べて` alone).
   The program matches it; no model decides. `調べてくれてありがとう` and `〇〇を調べて` stay ordinary
   messages. At a closed gate it gets the reply any message gets then, and no card. While look-ups are
   off (section 7) the reply says why, and no card is made. The same in a run that has no model since the
   desk's folder cannot be kept from it (section 4): nothing goes outside in such a run. A text of nothing
   but digits that may be the PIN is refused while one is set, as in any DM, and kept nowhere.
2. Like the stop, resume and page words, it is not written to `utterance`: only `run_work` records a
   message (`src/bot/mod.rs`, `src/bot/history.rs`). So it does not travel to kureha's own model with
   later messages.
3. A card comes back:

   > **調べもの #3 ― まだ渡していません**
   > 渡す文（これがすべてです）: 「〇〇の制度は来年から何が変わるか」
   > 上限の目安: 20分、1.00 USD（設定した値）。質問が返ることがあります。答えを待つのは 24 時間まで。
   > 渡した文は、外の調べもの係、そのモデル提供元、検索先に届き、取り戻せません。検索先のサイトに文の一部が伝わることもあります。メールの文や人の名前が入っていないか見てください。
   > [この内容で渡す] [やめる]

   The numbers are those of the settings when the card is made; the words hold none of their own.
4. The press hands over exactly the bytes of the row the card was drawn from, with the row's time,
   cost, currency and wait. These and kureha's two backstops, as they are set then, are written into
   the row when it is made and never change. **An approval holds for the values its card showed:** a
   setting changed later applies to later cards, not to this one or its job. What is neither on the
   card nor in the row is taken as it is set at the press: the month's amount, and the desk's
   ceilings. If the row's limits do not fit in them any more, nothing is handed over and the card says
   which one is in the way. A row in another currency than the one now set is not handed over; the
   person sends the text again. While look-ups are off nothing is handed over and the reply says why;
   the row stays `offered`, and its button counts again once a start finds the settings right.
5. The button is there only when the whole text is shown in both forms of the DM and holds no hidden
   or direction character: the rule a draft's DM has today (`approval::dm_text`, `hidden_in`).
   Otherwise no job is made, and the reply says why.
6. The button carries a random card name, never a row number or K. As for the answer buttons
   (`answer::before_send`), each time the card is sent it gets a new name, written down before, and
   the message's id and form are written when Discord took it. A press counts only with the name of
   the message that was written down so. A copy that Discord took without kureha knowing has buttons
   that find nothing. The month's cost and "one at a time" are checked again at the press. For `中止`
   alone the name is enough (section 6).
7. The person's own text may hold a pasted mail. kureha cannot know that. The card shows it whole and
   says so.

**The gate.** By the concept (`docs/design-concept.md`) things leave only through the gate, as numbered
sends with an undo window, and an act that cannot be undone is approved on the local screen, not in
Discord; the one exception was the answer to makiba (kureha#9). As built today, `src/gate/gate.rs`
passes replies to mail alone (`refusal`) and its sender only records; the concept has other acts that
cannot be undone in no phase yet. A hand-over cannot be undone, so the person made a second exception
for it.
It gets its own file in `src/gate/` with the gate's other rules: one place in `src/` that starts the
desk's command (a test scans for it, as for `makiba answer`), a number, an approval bound to the
bytes, one try of each `ask`. An answer to a question may be repeated with the same bytes (section 6).

**A stop always wins.** For a press and for a form alike, as `src/bot/answer.rs` does: the count of
stops and of cancels is taken when it arrives, before anything waits, and a closed gate or a stop on
its way ends it there. Under `gate_op`, just before each command that carries a text starts, the count
is compared again with the live gate. So a stop followed by a resume meanwhile hands over nothing, and
neither does the end of the process, which counts as a stop. The counts live in memory alone, and the
write of the closed gate can fail (`src/bot/stop.rs`). Therefore **no text goes out in a run of kureha
that did not itself get the press or form for it.** After a restart a text needs a new press.

**Forget runs in another process**, and expiry on a thread of its own; neither holds `gate_op`. So the
last check and the mark are one write: in one immediate transaction kureha compares `forgotten_at`,
`cancel_asked_at` and the state, writes that this text is being handed over, and adds the `handover`
row. That commit is the point after which the text counts as gone out. A forget that commits before it
wins, and no command starts. One that commits after it finds the mark, says that the text has gone or
is going out, and has the desk cancel and forget it.

## 6. From the press to the page

**Progress.** The card is edited, no new DM is sent: `渡しました`, `順番待ち`, `調べています`,
`質問が来ています`, then the end. kureha asks `desk show` every 30 s while a job is open, and after its
end only until the final cost is known (section 7).

**A question back.** The desk may ask one question in a job, of at most 1000 characters. A longer one,
or one with a hidden character, is not shown: kureha cancels the job and says so. It comes as a new
DM: a frame in kureha's words (from outside; how many hours the desk waits from when it asked; do not
write a PIN or a key here), the question without a frame and with link addresses written out and no
previews, as the page, and a button `答える`; until Discord took it, it is due again. The button opens a form that says its
text is handed out as it is; sending the form is the approval of that text. Today's form is one line,
and what comes back is trimmed and its full-width digits changed, for the PIN (`submitted` in
`src/bot/discord.rs`; `Typed::new` in `src/bot/pin.rs`). The desk's form goes its own way before that,
and its bytes go out as they came. It carries a random name bound to the job and the question's id. An
answer that may be the PIN is refused (`pin::may_be_one`).

The first form taken is the answer: its bytes are written down in the transaction that takes it, and
no other form is taken for that question, whatever becomes of the call. If the call fails or hangs,
kureha sends **the same bytes** again until `answered` names the question or the job has ended. The
desk answers a repeat as taken, so two calls are one answer. Each try passes the checks of section 5
with the count taken when the form arrived, so a stop ends the tries, also one that could not be
written down. After a restart kureha does not send it again by itself: it asks `desk show`, and if the
question still waits, a DM says that it is not known whether the answer arrived, with a button that
hands over the same bytes. The wait for the person does not use the job's time; after the job's wait
hours (first value 24) the desk ends it as `no_answer`.

While a limit setting is wrong, an answer still goes out: the job was approved with all its limits, and
they are in its row. It passes the same checks as with right settings: before each try kureha asks
`desk who` first, as at the press, and sends nothing when D or F is another than on the job's card;
`desk answer` carries both, so a desk moved after that `who` refuses it (section 4). With
`KUREHA_DESK` unreadable or unset none goes out, since a text goes only to a program that the setting
names now: the press and the form say so, nothing is written down as the answer, and the button counts
again after a start with the setting in order, if the question still waits.

**The page.** One line in a frame (it came back, an outside system wrote it, check it before use, what
it cost and how much of the month is used, as `0.42 USD、今月 6.10 / 30.00 USD`, or that the cost is
not known yet), then the page in at most two plain messages, as a model's answer goes today: no frame,
link addresses written out, no previews (`links_written_out`). At most 3000 characters with sources; a
longer one is cut and says so. `told_at` is written when Discord took every part; until then the page
is due again after a restart or a resume, so a part can come twice. The month's sum in the frame is of
the rows in the job's own currency. The month's amount stands beside it only when it and
`KUREHA_DESK_CURRENCY` are in order and that is the job's currency; otherwise the line says that the
amount cannot be shown.

**Cancel.** `中止` stands on the card until the page was told. The press is written at once and does
not wait for Discord. For a job under way `desk cancel` is then called until the desk has answered.
For a job that is `done` and not told, `withheld_at` is written and the page emptied: it is never due
again, also after a restart or a resume. Each part, and each retry of one, compares both marks just
before it is handed to Discord. A part already on its way cannot be called back, as at a stop today;
the card then says a part may still have come. From the press on the card says that what was spent, and
what has gone out, cannot be taken back. The button is there before the first part goes out, unless
Discord does not take the card; while kureha's own record fails at the card, the page waits. The press counts by the name of its card alone, also while that message
is being given up (section 5, point 6): a name belongs to one job, and ending it is never the unsafe
side. Where the command did not start and the row is `offered` again, the press dismisses it. A press on
a job that kureha itself is closing (section 8, `none`) leaves the mark as it is, and the card then says
what it says after the person's own cancel.

**Stop** ends outside jobs too:

- in the transaction that closes the gate (`EventLog::gate_closed`), every job in `calling`, `unknown`
  or `open` gets `cancel_asked_at`, as waiting sends are cancelled there;
- if that write fails, kureha still has the desk cancel those jobs, from memory, and tries the mark
  again. The stop's reply says already today when the gate could not be written. Should kureha end
  before the mark is written, a job may go on at the desk and its page be told, but no text goes out.
  While the mark cannot be written, a resume is refused and the gate stays closed;
- the reply does not wait for the desk; it names how many jobs it asks to end;
- at a closed gate only `desk who`, `desk cancel`, `desk forget` and `desk show` are called: none
  carries a text;
- an `ask` or `answer` already started is not called back; the job is cancelled right after;
- resume starts nothing again and says what became of the job. A page that had arrived before the stop
  and was not told is told after the resume.

## 7. What the desk does, and its limits

Each job is a conversation over the provider's API with the provider's own web search and web fetch,
and one tool of the desk's: "ask the person". The provider runs the searches and fetches; nothing the
model writes is run on the machine. A page that tries to steer the model finds no file, no shell and
no kureha. A command-line agent with web tools was not taken: it would run beside the person's files.

What is left, from the provider's page on web fetch: "untrusted input alongside sensitive data poses
data exfiltration risks"; the model fetches only addresses already in the conversation; a residual
risk stays. A search query can hold words of the request. Hence the card's words, and no mail added.

### The settings

Each number below is read from outside and stands in no code, also not as a default: the first values
stand in the two READMEs' set-up text alone, ready to be copied. A change takes effect with a restart,
without a new build.

kureha reads these from its environment, as its other settings:

| Setting | First value | Unit | What it does |
| --- | --- | --- | --- |
| `KUREHA_DESK_JOB_MINUTES` | 20 | whole minutes of work | Time for a job; goes on the card and to the desk |
| `KUREHA_DESK_JOB_COST` | 1.00 | amount, at most 6 decimals | Cost of a job; goes on the card and to the desk |
| `KUREHA_DESK_WAIT_HOURS` | 24 | whole hours | How long a question waits for the person; goes on the card and to the desk |
| `KUREHA_DESK_MONTH_COST` | 30.00 | amount | Cost of all jobs in a local calendar month |
| `KUREHA_DESK_CURRENCY` | USD | currency code, three capital letters | Of the two amounts |
| `KUREHA_DESK_STOP_WORK_MINUTES` | 30 | whole minutes | kureha's first backstop, on the time the desk says it worked |
| `KUREHA_DESK_STOP_HOURS` | 26 | whole hours | kureha's second backstop, since the hand-over, by its own clock |

With `KUREHA_DESK` set, one of these that is wrong or missing turns look-ups off and nothing else
(below). So a mistake never becomes a job without a limit, and never takes the mail down. With
`KUREHA_DESK` unset none of them is asked for. To turn look-ups off on purpose, `KUREHA_DESK` is unset,
not a limit put to zero.

The desk reads these from a settings file of its own, which its service and its commands find in the
same way. The service writes the values it started with into the record, and the commands go by those,
so here too a change takes effect with the restart of the service:

| Setting | First value | Unit | What it does |
| --- | --- | --- | --- |
| `most_minutes` | 60 | whole minutes | The desk's own ceiling for a job's time |
| `most_cost` | 5.00 | amount | Its ceiling for a job's cost |
| `most_wait_hours` | 72 | whole hours | Its ceiling for a question's wait |
| `currency` | USD | currency code, three capital letters | Of its amounts and prices |
| `wind_down_percent` | 75 | whole percent, 1 to 99 | From this part of a job's time or cost on it stops searching and writes the page |
| `model`, `prices` | from the provider's price list on the day of set-up | name; amount for each kind of token and for a search | What `cost` is worked out with |
| `request_searches`, `request_fetches`, `page_tokens`, `answer_tokens` | chosen by the measurement of slice 03 | whole numbers | The most one request may use; what the reservation is worked out with |

One that is unset, unreadable, zero or negative stops the desk's service, with its name; `who` and
`ask` then fail and name it too, so kureha offers no hand-over.

What stays fixed in the code is how the parts work together, not how much a job may use: the 30 s for
one call, its 256 KiB, how often kureha asks, the 60 s before a missing job is closed, the 1000
characters of a question and the 3000 of a page (what a DM can show), and one job at a time.

### When look-ups are off

kureha reads these settings once, at its start. With `KUREHA_DESK` set, look-ups are off for that run
when

- one of the seven limits is unset, unreadable, zero, negative, or too large to reckon with;
- `KUREHA_DESK_STOP_WORK_MINUTES` is not more than `KUREHA_DESK_JOB_MINUTES`, or
  `KUREHA_DESK_STOP_HOURS` not more than `KUREHA_DESK_WAIT_HOURS` and `KUREHA_DESK_JOB_MINUTES`
  together;
- `KUREHA_DESK` itself cannot name a program: it is not a JSON array of strings, is an empty array,
  begins with an empty string, or holds a NUL character. This document calls that "cannot be read". A
  setting that is set to nothing is unset (section 4).

None of these stops the start: the bot starts, and mail and everything else run as before. No value is
put in place of the wrong one. What a missing or unprotected folder does is not said here: that is
section 4 and kureha#317.

| | A limit is wrong | `KUREHA_DESK` cannot be read | `KUREHA_DESK` is unset |
| --- | --- | --- | --- |
| `調べて：` | A reply with the reason; no job, no model reads it, not in `utterance` | The same | An ordinary message |
| Press on `この内容で渡す` | Nothing goes out; the reason; the card stays | The same | The same; it says that look-ups are turned off |
| `やめる` on a card never handed over | Works | Works | Works |
| A job under way, its page, its final cost | Followed and told as ever | The same, by the command in its row | The same, by the command in its row |
| "Stop", `中止`, `forget`, both backstops | Work | Work, by the command in its row | Work, by the command in its row |
| The answer to a question | Goes out | Does not; the reason | Does not; the reason |

**Which command.** Where `KUREHA_DESK` can be read, kureha runs that one for every job, so a desk that
was moved is still reached. Where it cannot, or `show`, `cancel` or `forget` by it is a failed read of
any kind (it does not start, fails, hangs, answers as another desk or in a form that does not read),
kureha runs the command in the job's row, and only for these three, which carry no text. Where both
commands are the same the second call is left out. So "stop" reaches a job outside also when the setting
names a wrong program. The row first holds the command of its card. The one write before an `ask` puts
in the command it starts. After that only what a desk says with the row's D about the job puts in the
command that brought it; the write before a `desk answer` does not. So the row holds the last command
known to reach its desk. kureha runs it for as long as a job is under way, a page or a final cost is
still due, or a cancel or a forget has no answer. D is compared as ever.

**How the person is told.** One DM names every cause at once: the setting, what is wrong with it and
how it is written, in words that hold no figure of their own. For a pair that does not fit it shows the
numbers that were read; a value that cannot be read is never repeated. It is sent after the start, or
after the resume when the gate is closed. An event `desk_told` keeps the names and the kinds of fault,
and the notice's number. The DM comes again only when the causes differ from those last told, and one
DM says when look-ups work again; so neither a restart nor the passing of time repeats it. As for the
checks not in use (`src/gate/checked.rs`, `tell_unused`), only a notice that is queued or sent counts as
told: one that a stop dropped is written again after the resume. One still queued at a start is dropped
there and the settings are judged anew, as the gate does with its own (`src/gate/gate.rs`,
`old_queued`), and the general replay at a start leaves it out, so a warning from before a repair is not
sent. A start with `KUREHA_DESK` unset sends nothing and clears what was told.

`kureha doctor` names the same causes as `FAIL`, before the restart, as it does for the money settings,
which the bot starts without too. For the settings file of a service they stand in the `service` line,
which on systemd holds no value of the file. With `KUREHA_DESK` unset doctor says nothing of look-ups.

### Which limit does what

| Limit | Held by | When it is reached |
| --- | --- | --- |
| Time for a job | The desk | At `wind_down_percent` it stops searching and writes the page from what it has, and says so. At the limit `failed`, `time` |
| Cost of a job | The desk, before each request | The same, with `cost`. An estimate, not a ceiling |
| The desk's ceilings | The desk | kureha asks `who` before it makes a card: above a ceiling no job is made, and the reply names kureha's setting, its value and the ceiling. Should the ceiling have moved since, the press or the refusal `limit` says so. In each case no text was taken |
| Cost in a month | kureha | No hand-over button, and the card says how much is used |
| kureha's backstops | kureha | It cancels the job and tells the person |
| Jobs at once: one | Both | Nothing is handed over. This is how the thing is built, not a setting |

**A backstop does not cut a job that is worked on within its own limits.** A card is made only while
both backstops are above the job's limits (above), and they are written into its row with them. The job
is held to the ones in its row, whatever the settings say later. With the first values that is 30 min
and 26 h. A job approved with 40 min and a backstop of 50, before the settings went back to 20 and 30,
is stopped at 50, not at 30. So a backstop setting that is wrong or missing leaves no job without one,
and a changed one holds for later cards; `中止` ends a job sooner.
The second backstop runs on the clock from the hand-over, so it also counts time in which the desk had
the job and did not work on it. With one job at a time that is only while the desk's service is down;
a job held up so for longer than the difference is cut, though it did not use up its own limits.

### How a job counts in the month

A finished job counts with what it really cost, one under way with its limit, so that jobs under way
cannot pass the month unnoticed. A job belongs to the local month of its hand-over, as a call does in
`src/bot/money.rs`.

| State of the row (section 8) | Counts with |
| --- | --- |
| `offered`, `dismissed`, `refused`, `not_taken` | Nothing |
| `calling`, `unknown`, `open`, also while it is being cancelled | Its limit, or the cost so far if that is higher |
| `done`, `failed`, `cancelled`, and the desk says `cost_final` | That cost, lower or higher than the limit |
| The same without `cost_final`: lost, or cancelled or forgotten with no report yet | Its limit, or the last reported cost if that is higher, until the desk says `cost_final` |

- A job is handed over only if what counts in the month and the whole limit of the new job fit
  together in `KUREHA_DESK_MONTH_COST`.
- kureha goes on asking `desk show` for an ended job until `cost_final`, also at a closed gate: every
  30 s for the first hour after its end, then once an hour. The number is written also into a
  forgotten row.
- The month is counted from its start on with no upper end, and the time of a hand-over never changes. So a
  job stays in its month when the computer's clock is set back over the start of one and put right again.
- The month can still be passed by the part a job goes over its own limit. Then the message that ends
  the job says so, and no job is handed over until the next month or a higher setting.
- Only rows in the currency now set are added. So after a change of `KUREHA_DESK_CURRENCY` what was
  spent in the old one no longer counts, until it is set back; the README says so.
- While the month's amount or the currency is wrong, nothing is handed over, so nothing is compared.
  Jobs under way and ended ones go on writing their cost, in their own currency, into their rows. Once
  the settings are right the sum is counted from all rows of that currency, also those that ended
  meanwhile: a broken setting starts no month anew.
- The message that a job passed the month is sent only when the amount can be read and is in the job's
  currency.

**Where the figure comes from.** `cost` is what the desk works out from the usage the provider reports
for each request and from `prices`. A request that was cut off with no usage counts with what was
reserved for it. That part is an estimate, also once the desk says `cost_final`, and the true cost may
be lower or higher. kureha cannot check the figure: it comes from
the desk alone. A report that is too low, by a fault or an old price, lets more jobs out than the
person meant. What bounds that is the limit at the provider, which does not go by the desk. Slice 17
compares the desk's figure with the provider's bill.

**A limit at the provider.** The desk's key is made in a workspace of its own, not the default one, and
that workspace gets a monthly spend limit. Only an admin of the organization can make a workspace. When
usage reaches such a limit, requests are answered with an error (HTTP 400), which says when access
returns; the desk ends the job as `provider_limit` and the person is told. The provider's pages do not
say whether a request under way is finished, how late the limit cuts, or whether spend can pass it.
Slice 03 writes down what it sees of this. The provider's month may not begin at the same hour as
kureha's local one.

- kureha's caps for its own model are not touched: `src/bot/money.rs` adds up every row of `spend` of
  the account, the currency and the period, whatever it was for, so a job there would use up the cap
  that mail needs. The job's row holds its numbers instead.
- **The money limits are estimates.** The desk reserves before each request the most it may cost, and
  sends it only if that fits in what is left. The provider's page names no size limit for what a
  search brings back, so a job can pass its limit by part of one request. Slice 03 measures some real
  jobs with questions that hold nothing private, and writes down how many, which, and the largest
  overrun seen. That is a sample, not a bound.

## 8. When something goes wrong

| What happens | What kureha does | What the person sees |
| --- | --- | --- |
| `desk who` at the press names another desk or folder | No `ask`; the row stays `offered` | The reason |
| The card's own desk refuses `ask`, or any desk refuses it as `desk` | `refused`; does not count | The reason |
| `ask` gets any other answer from another desk | `unknown`, as when `ask` fails after its start | `届いたか確かめています` |
| The command does not start | Back to `offered` | `渡せませんでした`; the button is back |
| `ask` fails after its start (exit 1, for one), or takes over 30 s | `unknown`. Never `ask` again. `show` is asked | `届いたか確かめています` |
| ...`show` knows the job | It goes on as taken | The usual course |
| ...`show` says `none`, at least 60 s after the call | `desk cancel` until the desk has answered. Until then the job keeps its place and cost. A later `ask` with the key is refused | See the next two |
| ......the desk answers `taken` false | `not_taken`; stops counting | `届いていませんでした。もう一度頼むときは、同じ文を送ってください` |
| ......the same, after the person's `中止` or a stop | `not_taken`; stops counting | `中止しました`, that the look-up has not begun, and that the text may have reached the desk's program |
| ......`taken` true: the call landed between | `cancelled`; counts as section 7 says | `届いていましたが、確かめられなかったので中止しました。文は外に渡っています` |
| The desk's service does not run | `runner_seen_at` is `null`, or older than `KUREHA_UNREADABLE_MINUTES` (a setting kureha has today, default 10) | One DM, one when it is back |
| `show` fails | Again every 30 s; the job stays open | After `KUREHA_UNREADABLE_MINUTES` one DM, one when it is back. The minutes start anew with each job (`src/bot/health.rs` counts from the last good read, and between jobs nothing is read once the final cost is known) |
| `none` for a job that was taken | `failed` | One DM. Nothing is handed over again |
| The page twice, or another page later | The first one written down stays | Nothing |
| A page after a cancel or a stop | Not stored, not shown | The card stays `中止しました` |
| The same question again | Told once by its id | Nothing |
| Another desk answers a later command, or the set command fails in any other way | For `show`, `cancel` and `forget` the command in the job's row is run, unless it is the same (section 7). If that does not reach the desk either: a failed read; nothing about the job changes | Nothing, or as for a failed `show` |
| The desk that has the job never answers again | At the second backstop (first value 26 h) the job ends as `failed`, "lost", so that it no longer keeps the one place. It counts with its limit, or the last reported cost if that is higher, until the desk names the final cost, which is 0 if it never took the job. Its cancel or forget, and its cost, are still asked for | One DM |
| kureha restarts | The rows are read; `calling` becomes `unknown`; an answer not known as taken is not sent again by itself (section 6) | The usual course |
| The desk restarts | A job that was `waiting` starts as usual. One that was `working` ends as `failed`, `interrupted`: starting it again would spend again. One in `question` goes on waiting, with its first deadline and the time it had worked | One DM for the interrupted one |
| A start finds a limit wrong, or `KUREHA_DESK` unreadable or unset, with a job under way | No new hand-over. The job goes on as section 7 says ("When look-ups are off") | The DM of section 7, or none when `KUREHA_DESK` is unset; then the usual course |
| Neither the set command nor the one in the job's row reaches its desk any more | A failed `show`: again every 30 s, and at the second backstop "lost". Its cancel, its forget and its cost are still asked for | As for a failed `show`, then as for a lost job |

**The record's whole life.** One new table `job`, one row for each card, written by one file.

- States: `offered` → `calling` or `dismissed`. `calling` → `open`, `refused`, `unknown`, or back to
  `offered` only when the command did not start and no cancel was asked. `unknown` → `open` or
  `not_taken`. `open` → `done` or `failed`. `unknown` and a job being cancelled also → `failed`,
  "lost", at the second backstop. From `calling`, `unknown` and `open` also → `cancelled`, and from
  `calling` with a cancel asked → `not_taken`. All others are never left.
- A row is made by the person's message alone, never from another row. So a job's text stands in one
  row, and one forget reaches it. It is handed over only from `offered`.
- `cancel_asked_at` is written once, in `calling`, `unknown` or `open`, and never taken back. Every
  write of an answer of the desk compares it in the same transaction: once set, no answer opens the
  job or stores a page or question; it can only end the row (`cancelled`, also when the desk says
  `done` or `failed`; `not_taken`; `refused`, from `calling` alone). kureha repeats `desk cancel`
  until the desk has answered, also after a restart.
- **One question at a time for a row** (kureha#390), also with two kurehas on one record. A question first
  takes the row: it raises the row's number `asked_no` and writes when it began (`asked_at`). Its answer is
  written only while the row still has that number, else it is dropped whole, and an end is written
  with its numbers, page and command at once. A question that was cut off keeps the row 90 s at most. The
  hand-over takes the row as well; a `calling` that becomes `unknown` after 60 s raises the number, so a
  later answer to its `ask` changes nothing and `show` tells what became of the job.
- A cancel from memory, where the record fails for a job that is to be ended (section 6, "Stop"; kureha#324),
  takes no number. It waits out the same 60 s and 90 s by what kureha last knew of the row, but for no time
  that lies ahead of the clock: a `cancel` that overtakes an `ask` closes its key. It runs beside no
  other command about the job in the same process, and writes nothing. That no second kureha runs on the record
  is held by the lock its start takes. When kureha dies during such a `cancel`, the command can outlive it, and
  the next run may ask about the job beside it. That is safe by section 4: a further `cancel` leaves an ended
  job as it ended, `show` changes nothing, and no `ask` goes out for a job that was handed over.
- The two waits of 60 s run from `wait_from`: the time of the hand-over, or the moment kureha finds that the
  clock was set back behind it. The second is counted to the begin of the question that said `none`. When
  the waits start anew, `asked_no` is raised too, except in `calling`: an answer from before is dropped.
- A `cancel` answered by a job that has not ended writes the numbers and is asked again.
- `withheld_at` is written once, in `done` with no `told_at`. A page is due when the row is `done` and
  has none of `told_at`, `withheld_at`, `forgotten_at`.
- The row holds the limits its card showed (minutes, cost, currency, wait hours), the two backstops,
  and the D and F of its card, written once. The command is written with it, again by the write before the
  `ask`, and then only when another command brought word of the job with its D (section 7). The row also holds
  `cost` with `cost_final`, written as the desk reports them until `cost_final`, and never after. The
  month's sum is counted from these rows each time, as section 7 says; it is stored nowhere. "One at a
  time" counts `calling`, `unknown`, `open`, so a job being cancelled counts until the desk has said
  it ended, or it is lost.
- A forget or an expiry empties the texts and sets `forgotten_at` in one transaction. The same
  transaction turns `offered` into `dismissed`, and writes `cancel_asked_at` for a job under way.
  After it no press or form hands over anything, no DM of that row is handed to Discord, and an answer
  of the desk can only end the row and write its numbers (`taken`, `cost`, `cost_final`,
  `worked_seconds`), never a text. Every write and hand-over compares `forgotten_at` in its own
  transaction.
- `ended_at` is written with every end, of every kind, and `made_at` with the row. Expiry goes by them.
- Rows and numbers stay (`AUTOINCREMENT`). Events hold numbers, states and reasons, never a text.

A second small table holds the desk folders, as given and as followed. A row is made at a start, never
changed, and removed by the person's command `kureha folders` alone (kureha#342). Both tables have the `account` column that `tests/schema.rs` asks of every
table, not null and in no key or index, since that test drops the column from later tables.

## 9. Forget

`kureha forget --job 3` is new; the card names the number.

- **Reached:** request, question, answer and page in kureha's record and, by `desk forget`, the desk's
  copy, also in the files beside its record. The command writes `forget_asked_at`; the bot calls
  `desk forget` until the desk has said yes, also after a restart and at a closed gate, and while
  look-ups are off, by the command section 7 names. Yes is the state `forgotten` alone; any other answer
  is asked again. Until then the command's answer says that the desk's
  part is open. `desk forget` keeps `taken`, `cost` and
  `cost_final`, so a job forgotten while `unknown` still ends as `cancelled` or `not_taken`, and a
  forgotten job goes on counting in its month as section 7 says: with its limit, or the last reported
  cost if that is higher, until the final cost is known, then with that.
- **Not reached, and said:** what the provider, the search service and sites received; messages already
  in Discord, and a part under way to it; kureha's backups made before: the 7 daily ones, and those
  made before a change of the record's form, which stay until the person removes them
  (`src/backup.rs`).
- Each hand-over, of a request and of an answer, writes a `handover` row (provider `desk`), so the
  answer lists when it went out.
- `forget --source` cannot tell whether a job held text of that mail. Its answer names the jobs handed
  over since that mail was read, and the command. `forget --before` does not reach jobs, and says so
  when there are any.
- The texts of every job are emptied `KUREHA_BODY_DAYS` (default 30) after `ended_at`, however it ended
  and also when its page could not be told, or after `made_at` for a card never pressed, as mail bodies
  are (`src/bot/expire.rs`). The desk is asked to forget too. A job under way is left; it ends by the
  second backstop.

## 10. The answer is text from outside

- The page and the question go to the DM and the `job` row, and nowhere else: not into `utterance`, a
  prompt, an "about you" proposal, a draft or an event.
- kureha acts on `desk`, `folder`, `state`, ids, `taken`, `answered`, `reason`, `most`,
  `runner_seen_at`, `worked_seconds`, `cost` and `cost_final` alone. They can end a job, ask a
  question, warn, keep a card from being offered, and move the month's sum up or down: a final cost
  below the limit makes room for further jobs (section 7, "Where the figure comes from"). They approve,
  send and resume nothing: each further job still needs the person's press.
- No frame, since a frame means kureha's own word, and no button beside it but `答える`.
- `停止` or `yes` inside a page does nothing: only messages of the person's own id reach the bot
  (`src/bot/filter.rs`).

## 11. What this does not hold

- The desk is trusted as `makiba` is: a program of the person's own account. A faulty one could read
  kureha's files, or name a wrong folder. Two desks made by copying one record have the same D and are
  not told apart. What is bounded is its model, which has no tool on the machine.
- kureha's model child is refused the desk's folders, but not a copy elsewhere or a hard link made
  while kureha runs, as for the other protected files. A desk that ran before kureha was first given
  its folder is not refused until then. The child's network reaches the model provider alone, except
  that on macOS it may reach a program listening on the machine's own address at the relay's port.
- With the bot down, a job under way is not followed and kureha's backstops do not run; the desk's own
  limits do. It is taken up again at the next start.
- With `KUREHA_DESK` unreadable or unset, or naming a program that does not reach the job's desk,
  kureha still runs the program in a job's row until nothing of the job is open. If the person has
  removed that program, the job ends as lost at the second backstop, and a forget's part at the desk
  stays open.
- What a job cost is the desk's word, and only as right as the prices in its settings.
- A page can be wrong. Its sources are listed; nobody checks them.

## 12. What the person decided

Answered on 2026-12-25: yes to each recommendation, with the three conditions named at the top. The
last column is what a no would have meant.

| | Question | Decided | What follows | Had it been no |
| --- | --- | --- | --- | --- |
| P1 | Is looking into a question the first job? | Yes | Sections 4 to 10 are built | Another job of section 2, with a design of its own |
| P2 | A new repository for the desk? | Yes | Slices 02 to 04 belong to it. `tests/sender.rs` stays as it is | It goes into kureha's; `tests/sender.rs` is narrowed |
| P3 | Only what the person typed goes out, never a mail added by kureha? | Yes | A question about a mail means pasting it, seen on the card | A button on a mail is designed next |
| P4 | May a press in the DM, and a form sent there, hand a text out for good, with no undo window? | Yes: the text is typed by the person and seen whole, it reaches no other person, and it is asked from the phone | A second exception in the concept | On the local screen: safer, but not from outside the house. Or an undo window with `取り消す` |
| P5 | Does "stop" also end jobs outside? | Yes | What was spent is lost | The job goes on and spends; its page is told after the resume |
| P6 | 20 min and 1.00 USD a job, 30.00 USD a month, as estimates that can be passed? | Yes, until measured | First values of settings, all changed from outside. About 30 jobs a month if each uses up its limit, more when they cost less | Other numbers |
| P7 | The provider's API with a key of its own, billed by use? | Yes: only so do its tools run away from the machine | The person makes a workspace for the desk alone, sets its monthly spend limit, and makes the key in it | An agent on the machine: a sandbox is built first |
| P8 | Built now, before phases 3 and 4? | Yes: it needs neither | The concept's phases name it beside phase 2 | It waits |
| P9 | Its name, and is the repository public? | Public; the name was left for later: it is shirabe | Nothing of the person's goes into it | Private: the same code |
| P10 | Is this design kept in `docs/`? | Yes | This file | The Issues alone carry it |

Decided afterwards, on the same day (kureha#332): a wrong or missing limit turns off look-ups alone,
names the setting in the DM and in `kureha doctor`, and leaves the rest running. A job is still never
handed out without its limits. A job already outside can still be followed, stopped and forgotten by the
command in its row when the set one is gone or does not work; no text goes that way.

Decided on 2026-12-31 (kureha#508): a first trial begins once a job's page comes back and the job can be
cancelled and stopped. The warnings, forget, expiry, kureha's own backstops, the words of forget by mail
and the question are built after the trial has begun (section 14, "The first trial, and the order after
it").

## 13. On paper: the same form for makiba

Fits: a card with the exact text, one press, a key made before the call, states read by kureha, a
question that comes back, text from outside treated as such.

Does not fit: makiba's questions already reach the DM through `makiba screen model` and go back by
`makiba answer`, so a second way would show one question twice. What is asked is an Issue with a
definition of done, approved by makiba's rules, not a line. The result is a landed change after hours
or days, not a page. kureha cannot give makiba its minutes and money. Forget does not reach an Issue in
a public repository. And kureha ran two makiba commands then and no other (`AGENTS.md`); whether makiba
had one for new work was not checked. So nothing is generalised now.

Since then (kureha#353, 2026-12-26) new work for makiba has a form of its own, `src/gate/request.rs`: the
card with the exact text, the one press and the key made before the call, as here; no limits of time or
money, no page and no question. The two share how a card is sent, edited and tried again
(`src/gate/card.rs`, since kureha#319), and neither a table nor the rules of an approval. It names no makiba: who takes a request is
handed in. `src/gate/to_makiba.rs` is that one (kureha#378): it runs `makiba request`, off until the person
sets the most a day.

## 14. Slices

Numbered in the order first planned; each waits for the ones named. From 09 on the order of building is
the one under "The first trial, and the order after it" below, not that of the numbers. The numbers are
those of this table, not of Issues. 01 is this document with the concept's entries. **02 to 04 belong to
`suisya-systems/shirabe`**, 05 to 16 to this one, and 17 is a run of both.

| Slice | Scope | Declared test | After |
| --- | --- | --- | --- |
| 01 kureha, documents | This document, with the answers to P1 to P10 and the three conditions; in the concept what they decide, and the second exception that P4 makes | None: documents | The person's yes |
| 02 desk | CI on Linux and macOS first. The record, the six commands, the refusals, the forms, the order of checks and the exit codes of section 4, the service, the one folder, the settings file with the ceilings; a stand-in for the look-up | Each ceiling at two values, just within and just above, by the same built program; a changed file counts after the restart and not before; one unset, unreadable, zero or negative stops the service and is named; one key from two calls at once is one job; other bytes are refused; each command with another D is refused and changes nothing; `ask` and `answer` with another F, also by one byte, are refused as `desk` before stdin is read and change nothing, and without `--folder` are malformed; `who` prints F absolute with every link followed; after a link higher in the path (the home, for one) was turned elsewhere since `who`, F is another and `ask` and `answer` are refused; with the folder itself replaced by a link every command fails (exit 1); a refusal names the desk and folder that answer; `ask` checks in the order of section 4, so the same `ask` after a lowered ceiling is `limit` and `show` still tells the job; an `ask` whose F changes after the first check, while its stdin is still open (a link higher in the path turned then), is refused as `desk` under the lock and writes no job; `busy` while a job is `waiting`, `working` or `question`; exit 0 with a printed object, refusals included, 1 for a failure and 2 for a malformed call, both with empty stdout and a reason on stderr; each argument in and out of its form; the fields, `null`s and amounts of section 4; an unknown key is `none` with `cost_final` false, and a known key whose file cannot be read fails; `cancel` and `forget` of an unknown key refuse a later `ask`, with `taken` false and a final cost of 0; a restart ends a `working` job and starts a `waiting` one; forget leaves no text in any file of the folder, and keeps `taken`, `cost` and `cost_final`. The real output of each command in each state is kept as files | 01 |
| 03 desk | The look-up over the provider's API; reservation, winding down, both limits, `cost` from usage and `prices`, `cost_final`; cancel ends the request under way. Measures a sample of overruns, and what the workspace's spend limit does | Against a stand-in provider: only the two provider tools are asked for; a slow and an expensive conversation end as section 7 says, each at two values of the job's time and cost and of `wind_down_percent`; other prices give another cost; each `request_...` and `..._tokens` setting at two values gives another reservation; a cut request counts with its reservation; the provider's limit error ends the job as `provider_limit`; a steering page changes only the text | 02 |
| 04 desk | One question in a job; its wait | A second question is refused to the model; at most 1000 characters; the same answer twice is one, and `answered` still says so after the job has ended; the wait is not worked time and survives a restart with its deadline; the job's wait hours end it, at two values | 03 |
| 05 kureha | The desk folders: setting, record, refusal to the model children, start proof; README, doctor | `tests/desk_folder.rs`, the same test on each system through that system's own isolation: a child cannot open a file in the folder, there before or made later, also at a start without the setting, and in neither folder after a link was turned from one to the other between two starts; no isolation is made with `KUREHA_DESK` and no folder | 01 |
| 05b kureha | No model child when a desk folder cannot be kept from it; the rest goes on; DM, doctor, README | `tests/no_model_child.rs`: for each reason no child starts, and no call, cost or handover is written; stop and resume work, and a resume starts no child; mail waits unjudged for a start with a model. `tests/no_model_start.rs`: the built program's start goes on past such an isolation, and doctor fails until a start has a model | 05 |
| 06a kureha | Cut from 06 (kureha#318), with no table: the caller with stdin and bounds and the reader of the answers, in the forms of section 4; the seven settings and when look-ups are off, with README and doctor | `tests/desk_call.rs`: of the test of 06 what needs no row: the arguments and exact bytes, each outcome of an `ask`, which command is run, the answers that do not read, the bounds, the settings, the start and doctor | 02, 05, 05b |
| 06 kureha | What 06a leaves. The caller with stdin and bounds, in the forms of section 4, with D and F on `ask`; the `job` table and its states, which desk, the one write before a hand-over, `handover` rows, `unknown` to its end; the seven settings and when look-ups are off, with README and doctor; which command is run for a row; how a job counts in the month, and asking until `cost_final`. Nothing in the DM calls it yet | `tests/job_record.rs`: the desk gets the row's limits, at two values of each setting; one unset, unreadable, zero, negative or too large, each pair that does not fit, and a `KUREHA_DESK` that cannot be read: the bot starts, no `ask` is started, and doctor names the setting; the row keeps each value but the month's amount; for a row under way `show`, `cancel` and `forget` are started by the set command, and by the row's when that is unreadable or unset, and when the set one does not start, exits with an error, hangs, prints what does not read or answers as another desk, but only once where both are the same; also after the setting changed between card and hand-over and after the desk was moved; a month's amount or currency that was wrong for a while loses no row of the sum; each row of the counting table; a final cost below the limit makes room for a job that did not fit; a job under way keeps its whole limit reserved; the month at two values; after a change of currency the old rows do not count, and after the change back they do; exact bytes; one call for one row; a restart in each state; `none`, then a late `ask`, never two jobs; `taken` true and false are told apart; the refusal `desk` to an `ask` is `refused`, another desk's other answer to it `unknown`; `ask` carries the card's D and its F byte for byte as `who` printed it, and a desk moved between the two refuses it: `refused`; `show`, `cancel` and `forget` carry D alone and reach a moved desk; an `ask` that exits 1 is `unknown`; a refusal printed with exit 0 is `refused` also when the desk closed stdin before the text was written; a `cost` not in its form is a failed read; another desk's `none` or yes to a cancel changes nothing; an endless output and a child that reads no stdin end by the deadline; one file alone starts the command | 02, 05, 05b |
| 07 kureha | The word, the card, the press; README "What leaves your machine" | `tests/job_card.rs`: the card shows the set values, at two values of each; a setting changed after the card: the press hands over the values shown; a month lowered since, another currency, or a limit above the desk's ceiling: nothing goes out and the reason is said; while a limit is wrong or `KUREHA_DESK` cannot be read, the word gets the reason and is in no prompt and no `utterance`, a press hands nothing over, and the same card hands its values over after the repair; with it unset the word is an ordinary message and an old card says so; `やめる` on such a card works in all three, and the card stays dismissed after the repair; no `ask` without a press, at a closed gate, with a stop on its way, after a stop and a resume, over the month, or for another desk or folder; a desk moved between the press's `who` and its `ask`, which carries the card's D and F, refuses it before it reads the text, and the card says why; two presses, one `ask`; a card Discord took without an answer has dead buttons; a text not shown whole makes no job | 06 |
| 08 kureha | Polling, card states, the page with its cost and the month's sum, a lost or failed job | `tests/job_page.rs`: the cost and the month as set, a cost not known yet, a month passed; with a wrong limit, an unreadable `KUREHA_DESK` and none, a job under way is still followed and its page and final cost arrive; the cost line without the month's amount; told once over a restart and a resume; the first page stays; the page is in no prompt and no `utterance`; `停止` and a hidden link in it do nothing | 03, 07 |
| 09 kureha | Warnings: `show` fails, the service does not run, both are back; look-ups are off, and work again | `tests/job_health.rs`: once each, at two values of `KUREHA_UNREADABLE_MINUTES`; two jobs far apart give no false warning; each cause is named, all in one DM; none at a second start with the same causes, one when they change, one when look-ups work again; one that a stop dropped comes after the resume; one still queued at a restart is not sent after a repair, another fault or `KUREHA_DESK` taken away; none with `KUREHA_DESK` unset; no value that cannot be read is repeated | 08, 12 |
| 10 kureha | `中止`, `withheld_at` | `tests/job_cancel.rs`: in `calling`, `unknown`, `open` and `done`; between two parts, at a retry, while Discord answers, and over a restart; with a wrong limit, an unreadable `KUREHA_DESK` and none; a late success opens nothing | 08 |
| 11 kureha | Both backstops, as the job's row holds them, and "lost", by the cancel of 10 | `tests/job_backstop.rs`: just before and after each, at two values of each setting; a job keeps the backstops of its row when the settings change, are wrong or are gone, and is not cut within its own limits; a desk that reports no time meets the second one; a lost job frees the place, counts with its limit, or its last reported cost when that was higher, and then with its final cost, 0 when it was never taken, and its cancel is still asked for | 10, 16 |
| 12 kureha | Stop and resume | `tests/job_stop.rs`: in `calling`, `unknown`, `open`, and with an untold page; a stop with a wrong limit, an unreadable `KUREHA_DESK` and none; a gate write that fails, then a resume, then a restart: no text goes out; a hanging desk does not delay the reply | 10 |
| 13 kureha | The question's DM, the form on its own way, the answer and its repeats; what forget, expiry and the words of forget by mail owe to them (below) | `tests/job_question.rs`: the wait at two values; an answer goes out while a limit is wrong; none with `KUREHA_DESK` unreadable or unset, and the same button counts again after the repair; none to a desk that was moved while the question waited; `answer` carries the card's D and F, and a desk moved between a try's `who` and its `answer` refuses it before it reads the text; that refusal is read as such also when the desk closed stdin before the answer was written; a new command that answers `who` and fails at `answer` leaves the row's command, and a cancel still reaches the job by it; spaces and full-width digits unchanged; a second form after a hanging call is not taken and the repeat has the same bytes; no repeat after a stop, a failed gate write or a restart without a press; the first acknowledgement lost, then the job ended; an old form; a masked link and too long a question; the PIN's tests as they are; after a forget, no question and no answer in any table, a forget just before and just after the write that hands the answer over, from another process, and no question's DM, button or form does anything; an expiry with an answer in it; `forget --source` names a job whose answer alone went out since the mail was read | 04, 15 |
| 14 kureha | `forget --job`, the erasing function, `desk forget` until yes | `tests/job_forget.rs`: no text in any table; an erasure just before and just after the one write, from another process; an old button and a late page do nothing; forgotten while `unknown` still ends and counts, first with its limit and then with its final cost; a desk that is down is asked again after a restart, and the command, run again, says that the desk's part is open until the desk has said yes, and not after; forgotten with a wrong limit, an unreadable `KUREHA_DESK` and none | 09 |
| 15 kureha | What `forget --source` and `--before` say about jobs | `tests/job_forget_words.rs`: the jobs handed over just before and after the mail was read; `--before` says it does not reach jobs, and only when there are any | 11 |
| 16 kureha | Expiry by the function of 14 | `tests/job_expire.rs`: just before and after the age, for a card never pressed and for each way a job ends, with an untold page; an expiry against the one write; a job under way is left | 14 |
| 17 | The real key is made inside the desk's folder, not moved in, and only after both signs of `README.md`, "The outside program's folder", with one number (kureha#341); one real job goes out and comes back; one is stopped, one forgotten; the desk's figure is compared with the provider's bill; a limit is changed by its setting alone | The runs | 13 |

- kureha's stand-in for the desk answers with captures of the real output (as `tests/screen_shape.rs`
  does for makiba), so 02 comes before 06, and 04 before 13.
- kureha's CI runs the whole suite on Linux and on macOS. Each declared test of 05 to 16 runs and fails
  first on both.
- New files of 06 to 16 that hold the hand-over go into `src/gate/`, which the trust list names. Each
  new test file goes on the list by the person's own hand, in a change of its own right after its slice
  lands and before the next starts. That change has no test that fails first: `tests/trust_paths.rs`
  checks that each line reads and names what exists, and leaves the choice of files to the person.

Why it is cut so: hand-over, page, warnings, stop and forget have different owners today (`src/gate/`,
the outbox, `src/bot/health.rs`, `src/bot/stop.rs` with `src/store.rs`, `src/forget.rs`,
`src/bot/expire.rs`), and their tests can fail for separate causes. The shared cancel is built with its
button (10); the backstops and the stop use it. Forget and expiry share one erasing function and have
two triggers. 06 is not useful alone, but it holds the one thing that cannot be taken back, so it is
reviewed alone, with nothing that calls it. 02 stays one slice: no command is of use without the record
and the service, and kureha's slices need the captured output of all six commands from one built desk.

### The first trial, and the order after it

Decided by the person on 2026-12-31 (kureha#508). Until then `KUREHA_DESK` was to stay unset until 16
had landed.

**`KUREHA_DESK` may be set for a first trial once all of these are there:**

- the look-up (suisya-systems/shirabe#2; slice 03);
- the workspace at the model provider, with its key and its monthly spend limit (section 7); the key is
  made inside the desk's folder, and only after the steps of `README.md`, "The outside program's folder"
  (kureha#341);
- one or two real jobs of suisya-systems/shirabe#8;
- the page comes back (slice 08, kureha#320);
- `中止` (slice 10, kureha#322);
- "stop" ends outside jobs too (slice 12, kureha#324).

The key and the amounts are asked of the person on their own, when they are needed.

**Built after the trial has begun, in this order:**

1. the warnings (09, kureha#321);
2. forget a job (14, kureha#326);
3. texts emptied after their days (16, kureha#328), landed and running in the person's kureha within 30
   days of the begin of the trial, so that with the first value of `KUREHA_BODY_DAYS` no text stays longer
   than section 9 says;
4. kureha's own backstops (11, kureha#323);
5. what a forget by mail does not reach (15, kureha#327);
6. one question back (04, suisya-systems/shirabe#3, with 13, kureha#325);
7. the rest of suisya-systems/shirabe#8.

The run of 17 (kureha#313) comes after the slices, as before.

**Until each of these is built, the guard it brings is not there:**

| Not there yet | What it means for the person | Until |
| --- | --- | --- |
| Warnings | No DM comes by itself to say that the desk cannot be read, that its service does not run, or that look-ups are off. The reply to `調べて：` or to a press still says why they are off, as `kureha doctor` does | kureha#321 |
| `forget --job` | No command deletes what was asked, or its page | kureha#326 |
| Expiry | No text of a job is emptied by its age | kureha#328 |
| kureha's backstops | kureha itself ends no job that takes too long. The desk's own limits hold; a job whose desk never answers keeps the one place and counts with its limit, or the last reported cost if higher. Both backstop settings are still needed, and are written into each job's row | kureha#323 |
| The words of forget by mail | `forget --source` and `--before` do not name jobs, nor say that they do not reach them | kureha#327 |

**Meanwhile the person** puts nothing private into what they ask, keeps the amounts low, and ends a job
that nothing else ends by stopping shirabe's service. That stops the work: a job that was being worked on
ends as `interrupted` when the service starts again (section 8). A job still waiting would start then,
unless the desk has taken its cancel or its forget. **So the person presses `中止` on it and starts the
service again only once the desk is known to have taken that.** The press alone is not enough, and
neither is a job that kureha ended as "lost" (kureha#323): then the desk never answered. What shows it is
a card that says the job was cancelled or, for a forgotten job, whose card no longer changes (section 9),
an answer of `forget --job`, run again, that no longer says that the desk's part is open (kureha#326).
While neither shows it, the service stays stopped.

**Forget before the question.** kureha#326 was to come after kureha#325. It can go first, since nothing of
the approved design is lost: each rule about a question or an answer is held by the later of the two.

- kureha#326 holds `forget --job` for what a job has without a question: the request and the page are
  emptied, `forgotten_at` is set, a card never pressed is dismissed, a job under way is asked to be
  cancelled, and `desk forget` is called until yes. Afterwards no press hands anything over, no DM of the
  job goes to Discord, and an answer of the desk can only end the job and write its numbers, never a text
  (section 8). The command lists every `handover` row of the job.
- kureha#325 holds, with the question and its answer: the same forget empties both; the write that hands
  an answer over compares `forgotten_at` in its own transaction and adds its `handover` row; a forgotten
  job sends no question's DM, and its button and form do nothing; expiry empties both; `forget --source`
  also names a job whose answer alone went out since the mail was read.

The desk asks no question before suisya-systems/shirabe#3, which comes with kureha#325.

## 15. Checked and assumed

**Checked in kureha's code at 9d53969:** each statement above about what kureha does today that names a
file or a function. What kureha#332 changed was checked at 962a93b.

**Checked in the provider's documents (2026-12-25):** web search and web fetch run at the provider; both
take `max_uses`; fetch takes only addresses already in the conversation; a search costs 10 USD per 1000
plus tokens, a fetch only tokens; a workspace can have a monthly spend limit, a key can belong to one
workspace, only an organization admin makes workspaces, and a limit set this way answers with HTTP 400.

**Not checked, assumed:** what a real job costs, how long it takes, how good the page is; whether ending
a request early ends its cost; how late the workspace's limit cuts and whether spend can pass it; how
much of a request a search or a site sees; how long a form's answer may be at Discord (read in slice
13); everything said of makiba beyond the two commands kureha runs. The first values of the desk's
ceilings (60 min, 5.00 USD, 72 h) and of `wind_down_percent` are guesses.
