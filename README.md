# kureha

kureha is a resident program that talks to one person in a Discord DM and tells you what you asked
to be told of. Two systems can be connected to it, and it is of use with none of them:

| Connected | What you get besides the talk and the reminders |
| --- | --- |
| [makiba](https://github.com/suisya-systems) | Its pending decisions, read through `makiba screen model`: at once when one is new, and in the morning list |
| A mail folder | Which mail needs a reply, a draft of it for you to approve, and the morning list of both |

Of a system that is not connected kureha says nothing. One that is connected and cannot be read is
told to you.

It reads mail and sends none. Before you give it any, read "What leaves your machine".

kureha runs on Linux and on macOS. It needs a model command, such as `claude -p`.

## Setup

Do the steps in this order. Each one adds lines to the settings file,
`$XDG_CONFIG_HOME/kureha/env` (default `~/.config/kureha/env`), one `NAME=value` per line. Put a
value that holds spaces or quotes in single quotes, and write full paths: `~` and `$HOME` are not
expanded there.

```sh
cargo install --path .
```

### 1. Discord bot

1. In the Discord developer portal, make an application and open its Bot page. Leave the
   privileged intents off.
2. Copy the bot token and put it alone in `$XDG_CONFIG_HOME/kureha/discord-token` (default
   `~/.config/kureha/discord-token`), readable by you only (`chmod 600`). The token does not go in
   the settings file; `KUREHA_DISCORD_TOKEN_FILE` names another file.
3. Invite the bot (OAuth2 scope `bot`) to a server you are in, so that you can exchange DMs with
   it.
4. Turn on Developer Mode in Discord, copy your own user ID, and add:

```
KUREHA_PERSON_ID=<your Discord user id>
```

kureha answers that person's DM only.

### 2. Model

```
PATH=/home/you/.cargo/bin:/usr/local/bin:/usr/bin:/bin
KUREHA_MODEL='["claude","-p","--tools","","--strict-mcp-config","--model","<model>"]'
CLAUDE_CODE_OAUTH_TOKEN=<the token claude setup-token printed>
KUREHA_MODEL_ENV=CLAUDE_CODE_OAUTH_TOKEN
```

- `PATH` holds absolute directories with your model command, and with `makiba` if you use it: a
  service does not inherit your shell's `PATH`.
- `KUREHA_MODEL` is the command, as a JSON array. `kureha bot` does not start unless it reads the
  command as running with web fetch, web search and shell tools off. A program other than
  `claude` with no tools of its own is declared by name in `KUREHA_MODEL_NO_TOOLS` (names
  separated by commas, each equal to the first word of `KUREHA_MODEL`); kureha does not check the
  claim, and a declaration naming `claude` is ignored.
- The model runs with a fresh, empty `HOME`, so it does not see your own sign-in. Run
  `claude setup-token` once, or use `ANTHROPIC_API_KEY`. `KUREHA_MODEL_ENV` names, separated by
  commas, the variables passed to the model besides `PATH` and `LANG`.
- The model reaches `api.anthropic.com` only. For another provider, list its hosts in
  `KUREHA_MODEL_API_HOSTS`, separated by commas.
- On Linux the host must allow unprivileged user namespaces (`unshare -rn true` must work).
- The model cannot read kureha's database and token, nor makiba's keys in
  `$XDG_CONFIG_HOME/makiba` (else `~/.config/makiba`). If you moved those keys for makiba with
  `XDG_CONFIG_HOME`, `MAKIBA_PERSON_KEY`, `MAKIBA_OPERATOR_KEY`, `MAKIBA_APPROVAL_KEY` or
  `MAKIBA_GATE_KEY`, put the same variables here, as full paths.

### 3. Money caps

Without all five of these no model is ever called:

```
KUREHA_MONEY_CURRENCY=USD
KUREHA_MONEY_CAP_DAY=1.00
KUREHA_MONEY_CAP_MONTH=20.00
KUREHA_MODEL_NAME=<model>
KUREHA_MODEL_PRICES='{"<model>":{"currency":"USD","per_call":"0.02"}}'
```

kureha does not ask your provider what a call cost. It counts each call at the price you write
here, so write one that is not below the real cost. `KUREHA_MODEL_NAME` is the name the price and
the record go by; make it the model your command runs. With these example numbers the day's cap
allows 50 calls.

The number of calls is bounded too: `KUREHA_DAILY_CAP` (default 200 a day), of which mail may
take `KUREHA_MAIL_DAILY_CAP` (default 120, or three fifths of the day's cap when that is less).

### 4. Mail folder (optional)

kureha holds no mail credential and speaks no mail protocol. It reads a Maildir folder that
another program of your choice fills. That program must:

- deliver into Maildir folders (each with `cur/`, `new/` and `tmp/`);
- only fetch: nothing is sent, and nothing is written back to your mail account (no read marks,
  moves or deletions);
- fetch your sent mail too, so that kureha knows what you answered;
- keep running on a schedule. kureha only looks at the folders.

```
KUREHA_MAIL_DIR=/home/you/Mail/kureha/sent,/home/you/Mail/kureha/inbox
KUREHA_MAIL_SELF=you@example.com
```

`KUREHA_MAIL_DIR` names one folder, or several full paths separated by commas. If a mailing list
hands your own mail back to you, name the sent folder first. `KUREHA_MAIL_SELF` holds your own
addresses, separated by commas; without it no mail is judged and no reply is awaited.

**The model cannot open these folders.** kureha reads them itself and hands the model only the texts it
decides on. A start writes each folder named here into kureha's record, and a folder in the record stays
closed to the model, also after the setting is gone; each start tries it. A folder that is not there yet
is closed from the moment it is made. When kureha cannot keep a folder closed, it runs **without a model**
until that is put right; see "When kureha runs without a model".

**A folder that could not be written into the record is closed only while the setting names it.** Do not
take away or change `KUREHA_MAIL_DIR` after a start whose log says
「メールや予定のフォルダ（KUREHA_MAIL_DIR、KUREHA_CALENDAR）の全部または一部を…記録できませんでした」, or that ended before it
could say anything, until a later start has gone through without that line. The same goes when `KUREHA_DB`
names another record or an old copy: it does not know the folders written since, so name them again.

So give the mail folders:

- a last name in plain letters, digits and signs, without `"`, `\`, `[`, `]` or `^` (`sent`, not `送信済み`);
- nothing but mail: not your home, kureha's record or token, the temp folder or the model's command;
- no file with a second name (a hard link) outside the folders named here, as some backups make, and no
  folder inside that kureha may not list;
- not some hundred thousand files, which a start may not get through in its 10 seconds.

Three more things keep mail closed:

- Stop kureha and the fetching program before you make a link, change where one leads, or mount or unmount
  something, anywhere on the path of a mail folder or at its `cur`, `new` or `tmp`. Then start kureha, and
  only then the program. kureha looks where links lead when it starts: until the next start the model can read mail in a
  place a new link leads to.
- The program makes each message inside the folder, in `tmp/`, and renames it from there, as mbsync does.
  On Linux a file that was elsewhere when kureha started, and is moved in, may stay open to the model.
- To move a mail folder, stop kureha, move it, write the new path here, and start kureha. The model can
  read mail at a place kureha was never told of, or a copy of it.

One example is [mbsync](https://isync.sourceforge.io/) (isync), in `~/.mbsyncrc`. It was written
from mbsync's online manual and has not been tried against a mail server, so check after the first run
that nothing changed in your account (an unread mail is still unread).

```
IMAPAccount kureha
Host imap.example.com
User you@example.com
PassCmd "<a command that prints your password>"
TLSType IMAPS

IMAPStore kureha-remote
Account kureha

MaildirStore kureha-local
Path ~/Mail/kureha/
Inbox ~/Mail/kureha/inbox

Channel kureha-inbox
Far :kureha-remote:
Near :kureha-local:
Sync Pull
Create Near
Remove None
Expunge None
SyncState *

Channel kureha-sent
# the name your server gives its sent folder
Far :kureha-remote:"Sent"
Near :kureha-local:sent
Sync Pull
Create Near
Remove None
Expunge None
SyncState *

Group kureha kureha-inbox kureha-sent
```

Run `mkdir -p ~/Mail/kureha && mbsync kureha` once, then every few minutes from cron or your
scheduler. kureha tells you when no new mail has arrived for `KUREHA_MAIL_SILENT_HOURS`.

**To be told when the fetching stops or fails**, and not when simply no mail came, have the program
say how each run went, in a small file named by `KUREHA_MAIL_STATUS` (a full path):

```json
{"interface": 1, "last_good": "2027-01-04T00:00:00Z", "failing": null}
```

- `last_good`: when the last run that fetched everything began, as a time with its zone, or `null`
  when none ever did. A failed run leaves it as it was.
- `failing`: `null` when the latest run went well, else why it did not, in one of these words:
  `signed_out`, `permission`, `limit`, `unreachable`, `format`, `other`.
- Both keys are always there, and the file is at most 64 KiB. Write it beside and rename it, so that
  kureha never reads half of it.

You are told once when `last_good` is older than `KUREHA_STALE_MINUTES`, also when the program itself
stopped, and once when the file gives no good run for `KUREHA_UNREADABLE_MINUTES` (it is missing, does
not read, or `last_good` is `null` or more than 5 minutes ahead of this machine's clock). While the
setting is there, `KUREHA_MAIL_SILENT_HOURS` is not used. Without `KUREHA_MAIL_DIR` it has no effect.

For the mbsync example, save this as a script, let your scheduler run it in place of `mbsync kureha`,
and set `KUREHA_MAIL_STATUS=/home/you/Mail/kureha-status.json`. mbsync does not say why it failed in a
form a script can rely on, so the word is always `other`; its own output has the reason. Let no run
start before the one before it ended, or an older result can replace a newer one.

```sh
#!/bin/sh
status="$HOME/Mail/kureha-status.json"
began=$(date -u +%Y-%m-%dT%H:%M:%SZ)
if mbsync kureha; then
  last="\"$began\"" failing=null
else
  last=null failing='"other"'
  if [ -e "$status" ]; then
    # Keep the time of the last good run; when it cannot be read, leave the file alone.
    last=$(sed -n 's/.*"last_good": \([^,]*\),.*/\1/p' "$status") && [ -n "$last" ] || exit 1
  fi
fi
printf '{"interface": 1, "last_good": %s, "failing": %s}\n' "$last" "$failing" > "$status.$$" &&
  mv "$status.$$" "$status"
```

#### Today's events in the morning list (optional)

kureha makes no call to a calendar and holds no credential for one. It reads one file, which another program
of your choice replaces after each fetch, and lists today's events from it. Name the file by its full path:

```
KUREHA_CALENDAR=/home/you/kureha-calendar/calendar.json
```

```json
{"interface": 1, "last_good": "2027-01-04T00:00:00Z", "failing": null,
 "from": "2027-01-04T00:00:00Z", "to": "2027-01-18T00:00:00Z",
 "events": [{"calendar": "made-up", "id": "made-up-1", "title": "Made-up meeting", "place": "", "notes": "",
   "start": "2027-01-04T01:00:00Z", "end": "2027-01-04T02:00:00Z", "all_day": false,
   "status": "confirmed", "answer": "accepted"}]}
```

- `last_good` and `failing` are as in `KUREHA_MAIL_STATUS` above. `from` and `to` are the period fetched;
  `from` is no later than the fetch, and `to` is well past the end of the day.
- `calendar` and `id` are not empty, and no two events have the same pair. Each occurrence of a repeating
  event is an event of its own, with an `id` of its own.
- `start` and `end` are times with their zone. With `"all_day": true` they are dates, and `end` is the day
  after the last one.
- `status` is `confirmed`, `tentative` or `cancelled`. `answer`, which you gave to an invitation, is `accepted`,
  `tentative`, `declined`, `needs_action`, or empty when nobody asked.
- Every key is always there, and the file is at most 4 MiB. One fault, and kureha takes nothing of the file:
  what it knew before stands. Its log says which rule is broken and where, and no word of the file.
- The program writes the new file beside the old one, in the same folder, and renames it.

What you see:

- The morning list begins with the events of today that are not over, also when nothing else is to be listed:
  title, place and times. Cancelled events and those you declined are left out.
- When the last good fetch is older than `KUREHA_STALE_MINUTES`, the list says as of when the events are. If it
  knows none of today then, or the period fetched ends before today does, a list that goes out anyway
  says 「今日の予定は分かりません」. No such line and no events means that there are none. Where
  it knows some events of such a period, the list says that there can be others.
- You are told once when the last good fetch is that old, also when the program itself stopped, and once when the
  file gives no good fetch for `KUREHA_UNREADABLE_MINUTES`.

**Give the file a folder of its own, with nothing else in it.** The model cannot open that folder, under the same
rules as a mail folder above, so what is said there of names, links, hard links and moves holds here. With the file directly in
your home folder, kureha runs without a model. The file itself may not be a link, and its path begins with `/`:
else kureha does not read it, and tells you so. `kureha doctor` names the calendar among what the service is
connected to and does not judge the file or its folder yet.

### 5. makiba (optional)

Put `makiba` on the `PATH` of the settings file and add:

```
KUREHA_MAKIBA=on
```

Without this line kureha decides at each start: makiba is connected when kureha has read it before, or
when `makiba` is on that `PATH`.

- `KUREHA_MAKIBA=off` turns makiba off from the next start of kureha, also when kureha has read it
  before. DMs about its entries that had not gone out yet never come, entries you put off do not come
  back, and nothing is said of makiba, also after you uninstall it. A put-off button on an old DM
  answers that nothing was put off. Mail, reminders and talk go on. `kureha` and `kureha order`, run
  by hand, still read makiba's screen, but record no entry.
- To turn it on again, write `KUREHA_MAKIBA=on` and start kureha again. After its first good read of
  makiba one DM tells every entry that still waits as new, also those you were told of before; what was
  answered meanwhile is in no new DM. An entry whose put-off time passed meanwhile is in that DM and
  does not come a second time; one put off to a later time comes at that time too.
- An empty value is as no line at all. Any value but `on` and `off` is told in the log and by
  `kureha doctor`, and makiba stays connected. If you uninstall a makiba that kureha has read and do
  not turn it off, kureha tells you that it cannot be read.
- The record of an older kureha can lack any sign that makiba was read, mostly where makiba never had
  a pending entry. If that makiba is not on the `PATH` when you update kureha, it counts as not
  connected, and an outage that was already running ends. `KUREHA_MAKIBA=on` keeps it connected.
- When you connect makiba and start kureha again after a list time of the same day, the notice of that
  time can still come, about the entries pending now.

### 6. Check

```sh
kureha doctor
```

`kureha doctor` checks in one run what the bot needs, one line each: `ok`, `WARN` or `FAIL` with
what to do.

- The `service` line, on Linux and on macOS, judges the settings file itself, as the service would
  read it. On Linux it prints no value of that file, and it is left out where there is neither
  that file nor an installed unit.
- `doctor` fails for every setting whose value keeps `kureha bot` from starting, on the `service`
  line for the settings file and on another line for your shell. One exception on Linux: a file
  written in a form only systemd reads (a line continued with `\`, a quoted value over several
  lines) is not judged, and the `service` line says so with a `WARN`.
- Every other line (person id, model command, token file, makiba, database, money
  settings, `KUREHA_MODEL_ENV`, mail) judges your shell's environment. Where the `service` line
  could judge the file, a setting that only your shell lacks is a `WARN` there and the `service`
  line decides.
- The `makiba` and `mail` lines say whether each is connected (`つないでいます`) or not
  (`つないでいません`), and the `service` line ends with the same for the service. Not connected is
  `ok`.
- Where `KUREHA_DESK_DIR` is set, a `desk folder` line says for the service, for your shell or for both
  whether kureha's record knows that folder; see "The outside program's folder".
- Where `KUREHA_DESK` is set, a `look-ups` line judges that command and its seven limits in your
  shell, and the `service` line those of the settings file; see "The limits of a look-up".
- `FAIL last start` says that kureha runs without a model since its last start, why, and what to do; see
  "When kureha runs without a model". The line stays until a start has a model.

It also names what would leave the bot running and doing nothing: money settings, a variable of
`KUREHA_MODEL_ENV` that is not set, and the mail folders and address. It never prints the token,
never calls Discord, runs no model and opens no mail.

### 7. Start

Linux (systemd):

```sh
kureha service install
systemctl --user daemon-reload
systemctl --user enable --now kureha.service
```

`kureha service install` writes `$XDG_CONFIG_HOME/systemd/user/kureha.service`, which runs
`kureha bot` with the settings file and restarts it on failure. It prints the `systemctl` lines and
does not run them. `kureha service uninstall` removes the unit.

macOS:

```sh
kureha service install
```

This writes `~/Library/LaunchAgents/io.github.suisya-systems.kureha.plist` and prints the two
`launchctl` lines to run. The service starts at login and again after a failure. kureha reads the
settings file itself, one value per line; a form systemd would read differently (a continuation,
a quote left open) stops the start and names the line. The log is
`~/Library/Logs/kureha/kureha.log` (with `kureha.log.1`, each at most 5 MiB). A service gets a
short `PATH`, so set `PATH` in the settings file. On macOS one gap is left in the model's network
bound: it can also reach a program listening on the Mac's own address at exactly the port the bot
picked for it.

### One bot on a record

One `kureha bot` runs on a record. A second one says so, in your language, and ends: it changes
nothing in the record, sends no DM and does not connect to Discord. Started by hand it says it on
the terminal and ends at once. Started by the service it says it in the log, waits 60 seconds and
ends, and the service starts it again: once the first bot has ended, the service takes over within
about a minute. A bot that was killed holds nothing; the next start needs no step by hand.
`kureha forget` and the other commands work beside a running bot.

A running bot holds the file `<record>.running` beside its record (`KUREHA_DB`, which must be a
file's path, not one that begins with `file:`). This is not guarded, so keep to it:

- Stop kureha before you put a copy of the record back, move the record or its folder, or turn a
  link on its path. Do not delete `<record>.running` while kureha runs.
- Do not give the record a second name, by a hard link or a bind mount of the file, and do not
  keep it on a network file system without working file locks.
- When you update kureha, stop the old bot: a version from before this does not hold the file.
- Two records with one Discord token are still two bots that both answer.

**After an older copy of the record was put back**, kureha starts stopped. It cancels every send that
waited in the copy and voids every approval that could still lead to a send, and says so in one DM with the
number of each. No reply, draft or reminder goes out and no model is asked until you send `resume`; then it
shows you each draft that waits again, and a reply goes only after you approved it again. A look-up that was
already handed over is still asked about, and ended by its limits: this start ends none, unlike `stop`.
kureha does not know what you did after the copy was made, so look at this before you resume:

- A reply that was sent since can look as if it still waits.
- What you deleted with `kureha forget` can be back. Run it again.
- The number of a decision you made after the copy can be given to another one. So
  `kureha forget --decision` shows which decision has the number now before it deletes anything. The card of
  a decision made after the copy stays in Discord with its words: the record does not know it, and no forget
  reaches it.
- A reminder you deleted, corrected or marked done since is as it was in the copy, and you are told of it
  after `resume`. DM `お知らせ` lists them before that; `済んだ` and `消す` work there while kureha is stopped.
- A reminder that the copy holds as deleted, less than 24 hours before, can still be taken back: the
  `元に戻す` from before is refused, so the DM says how many there are, and `お知らせ` lists them with a
  new one, also before `resume`. The 24 hours count from the deletion.
- A lock after wrong PINs can be gone.
- A page you held back since with `中止` can come after `resume`.

kureha sees that a copy was put back by the file `<record>.mark` beside the record. It cannot see it when a
whole folder, disk or machine was put back, when the copy was made while kureha ran, or when an older
kureha that does not look was used on the record in between. Then delete `<record>.mark` before you start
kureha: without it, a start always takes the record as an older one. When a link leads to the record, the
mark is beside the real file, which `realpath <record>` prints.

kureha starts the same way when it cannot tell that the record is the one it used last: at the first start
after an update from a version that did not look, and when `kureha pin set` ran before the very first
start.

## What leaves your machine

kureha sends no mail and posts to no outside service. The only sender built in is a dry run: it
records a send and delivers it to nobody. Two parties do receive text of your mail.

**The model provider**, through your model command:

- To judge whether a thread needs a reply: its newest 5 messages, each as its text (at most 4000
  characters), its date and whether you wrote it.
- To write a draft: the text of the mail to answer and of the other messages of its thread, whole,
  with the time kureha read each one. A way of writing you approved on the page goes along.
- To propose a new way of writing, after you edited several drafts: up to 10 of them, each both
  as kureha wrote it and as you approved it, with how much you changed and what became of its
  send, and the way of writing in use.

No header is handed, so no subject or address unless the text itself quotes it. Attachments are
not handed. Outside mail, the provider also gets your DMs to kureha with the recent turns before
them, the "about you" lines you confirmed, and makiba's pending entries. With each DM it also gets
the date and time where you are, and the clock times that `朝`, `昼`, `夕方` and `夜` mean to you; not
the name of your time zone.

**Discord**: the DMs to you carry subjects, senders, the draft's text and recipients, and check
warnings that can quote a mail. With `KUREHA_CALENDAR` they also carry the title, place and times of
today's events. An event's notes, its calendar and your answer go nowhere, and the model provider gets
nothing of an event unless you write of it in the DM.

makiba's secretary, and through it its model provider and perhaps a GitHub Issue, receives the text of a
request you press, once you turned that on; see "Asking makiba for new work from the DM".

**The outside program**, only with `KUREHA_DESK` set and only at your press: the text you wrote after
`調べて：`, as its card shows it, and nothing else. From there it reaches that program's own model
provider and its search service, and parts of it can reach the sites it searches. It cannot be taken
back. kureha's own model does not get such a message.

The record stays on your machine, in `KUREHA_DB` (default
`$XDG_STATE_HOME/kureha/kureha.db`, else `~/.local/state/kureha/kureha.db`), with daily copies
beside it (7 kept). A mail older than `KUREHA_MAIL_WINDOW_DAYS` is not read in, and a mail's body
is emptied `KUREHA_BODY_DAYS` after it was read. So are an event's notes; its title, place and times stay
until you forget it.

## What you see each day

What comes from makiba, from mail or from a calendar is there only when that system is connected; with none ever
connected the morning list holds your reminders alone, and with none open there is no list.
`KUREHA_MAKIBA=off` leaves out everything of makiba, also what kureha had read before. If you take
mail away after kureha has read some, the mail it recorded can still be listed. If you take the calendar away,
no new list names an event; a list that was made before and could not be sent yet still goes out as it was made.

- **The morning list**, at `KUREHA_LIST_TIMES` in `KUREHA_TIME_ZONE`: today's events ("Today's events in
  the morning list"), the reminders you were told of
  and have not marked done, makiba's pending entries
  (buttons `1時間後` and `明日9:00` put them off), the mail that needs a reply, the mail kureha
  could not read, and the replies you are still waiting for after `KUREHA_AWAITED_DAYS`. New
  makiba entries also come at once.
- **A draft**, for each mail that needs a reply: `このまま承認` approves it, `画面で直して承認`
  opens a page to edit it first, `返信不要にする` takes the mail off the list. Approving sends
  nothing.
- **After an approval**, a DM with `送る`. A press numbers the send and records it 5 minutes later
  (`取り消す` stops it meanwhile). It is a dry run: **nobody receives anything**, so send the reply
  yourself from your mail program. If a check doubts a draft, the button is `警告を承知で送る`.
- **What you asked to be told of.** DM `金曜の夕方に、振り込みのこと言って` and kureha tells you then,
  in this DM. The program reads the request first, with no AI. When the words and the time are
  plain it remembers at once and says so, with `取り消す`. Otherwise it asks with buttons, and
  remembers nothing until you press a time. A request the program cannot read, such as
  `週末に、振り込みのこと言って`, the AI reads as it answers you: a card then says so and shows what it
  read. The AI can misread or miss a request, and it too remembers nothing: only your press does. A
  request sent while kureha is stopped is not
  remembered. A time that passes while it is stopped or not running is told late, once it runs.
  The DM that tells you has `済んだ`, and `あとで` for an hour later, this evening
  (`KUREHA_TIME_EVENING`, while it is still to come) or tomorrow morning (`KUREHA_TIME_MORNING`),
  when it comes again. Until you press `済んだ` it stands in each morning list, also while it is put
  off. Your last press holds: a time brings back one you marked done. These buttons work also while
  kureha is stopped. What you were told of before this version had them counts as done.
- **What is remembered.** DM `お知らせ` or `reminders`, that word alone, for the list of your
  reminders: those to come, those you were told of and have not marked done, and those put off, by
  time, 5 a page. No AI is asked, and it comes also while kureha is stopped. Under each:
  - `済んだ`, once you were told of it, does what it does on the DM that told you.
  - `直す` opens a form with its time and its words. The program reads the time as it reads a
    request. When it is plain the reminder is changed at once. When it is not, a card asks with
    buttons, and nothing is changed until you press a time. Nothing is corrected while kureha is
    stopped.
  - `消す` deletes it: you are not told of it any more. `元に戻す` on the answer brings it back
    for 24 hours, and a time that passed meanwhile is told at once. After them kureha takes the words
    out of the reminder and of its DMs in the record; if it is stopped then, once you resume it. The
    DMs you already got stay in Discord, and the daily copies keep the words until they are replaced.
    What you also said to the AI, such as a request it had to read, stays with your conversation
    until `kureha forget --before`.
  - After an older copy of the record was put back, the list also names each deletion that can still
    be taken back, behind the others, with `元に戻す` ("After an older copy of the record was put
    back").
- **Pages.** DM `画面` or `screen` for a one-time link to a page of what is pending, put off and
  told today. A link to "about you" comes too once it has lines, and one to the proposed ways of
  writing while one waits. The links open only on the machine kureha runs on, unless you follow
  "Opening the pages from another machine".

### Asking to look something up

Leave this off until a first trial can begin. It needs all of these: the outside program can look a
question up; its workspace at the model provider has its key and a monthly spend limit; and one or two
real jobs of it have been run (suisya-systems/shirabe#8). kureha's own part is there: it shows the page
that comes back, ends a job with `中止`, and ends it with `stop`
(`docs/outside-job.md`, "The first trial, and the order after it").

Some guards are built only after the trial has begun. Until then `kureha forget` deletes neither what you
asked nor its page, no text of a job is emptied by its age, kureha itself ends no job that takes too long,
and `kureha forget` for a mail does not name jobs. So put nothing private into what you ask, keep the
amounts low, and stop the outside program's service to end a job that nothing else ends. A job that had not started yet would start when
the service starts again: press `中止` on that job, and start the service only once its card says that
the job was cancelled. The press alone only asks the outside program for it.

With `KUREHA_DESK` and its limits set, a DM that begins with `調べて：` (or with a first line of `調べて`
alone) brings a card with your exact text and the limits of time and cost. Nothing goes out before you
press.

- `この内容で渡す` hands exactly that text to the outside program, once. If nothing was handed over (a
  stop, another look-up under way, no room in the month), the card says why, and you can press again.
- `やめる` ends the card. It works also while kureha is stopped or look-ups are off.
- A stop leaves a waiting card as it is, but a press from before or during the stop hands nothing over.
  A text on its way is not called back.
- The card keeps the limits it shows, also when you change the settings after it.
- kureha makes no card of a text it cannot show whole, so of more than about 1,500 characters, or of one
  with characters that show nothing. The reply says which.
- Once the text is handed over, the card says where the look-up stands: waiting, at work, or with a question.
  A question cannot be answered yet, so the look-up ends after the hours the card names.
- The page comes in messages of its own, below a line of kureha's: at most two, so a long page is cut. An
  outside program wrote it, so check it before you use it. A look-up that ends without a page is told
  once, with the reason. kureha never hands the same text over again by itself.
- That line also says what the look-up cost and how much of the month is used. A cost that is not known
  yet comes on the card later.
- `中止` is on the card from the press until the page was sent to you. It asks the outside program to end the
  look-up, again and again until that answers, and the card says when it has ended. A page that is back
  already is not sent any more; a part on its way can still come. It works also while kureha is stopped
  or look-ups are off. What was spent, and the text that went out, cannot be taken back.
- `stop` ends every look-up under way for good, as `中止` does, also while look-ups are off. Its reply says
  how many, and the reply to `resume` what became of each. A page that was back before the stop, and not
  sent yet, is sent after the resume, unless you press `中止` before.
- kureha sends you a DM when it has not been able to read where a look-up stands for
  `KUREHA_UNREADABLE_MINUTES`, or when the outside program's service has shown no sign of itself for that
  long, and one more when each is over. It notices these only while it still asks about a look-up.
- When look-ups are off because of a setting, one DM names every cause, and one says when they work again.
- Whoever holds your Discord account can press the button too.

### Permitting talk with an AI outside

kureha is to answer questions of the DM with the help of an AI outside, under a permission you give once
(`docs/talk.md`). **That is not built yet: the permission can be given and ended, nothing uses it, and nothing
goes out under it.** You will be asked for a new one when it is.

1. Where kureha runs, with `KUREHA_DESK` and its limits set:
   `kureha talk offer --days 30 --minutes 3 --cost 0.50 --month 10.00 --chars 8000`. There are no default values.
   This writes an offer, which allows nothing and lapses at the end of the day.
2. DM `外に聞く許可`. The link that comes opens once, on the machine kureha runs on (or through the forwarding
   below). The page shows every limit; `この内容で許可` there gives the permission.
3. A DM tells you of it. Before Discord took that DM it is not in force. If you did not give it, end it.

- To end it, DM `外に聞かない`, also while kureha is stopped, or run `kureha talk end`. A newer permission, its
  last day and an older copy of the record put back end it too. A stop does not.
- `kureha talk` says whether it is in force, or why not.
- The amounts decide whether a new question may start. One that has started can cost more, and the month can
  pass its amount by that.
- The three commands use the service's record and settings where your shell sets none, and print which record.
- kureha does not see every copy that was put back (see "After an older copy of the record was put back").
  After one it did not see, a permission you ended since can hold again: run `kureha talk end` then.

### Answering makiba from the DM

By default a makiba entry is answered only with `makiba answer` in your own shell. To get the
buttons `はい` and `いいえ` on the DM of a new entry, and of one that comes back after you put it
off, add `KUREHA_ANSWER_BUTTONS=on` to the settings file and restart kureha. It needs a makiba whose
`makiba answer` knows `--shown`.

- A press answers at once, as you, with your own makiba key, and kureha cannot take it back. The DM
  says when makiba has recorded it. If the question changed after the DM, nothing is sent.
- If makiba's reply is lost, the DM says that the result is not known, and kureha does not send it
  again: look with `makiba answer`.
- Whoever holds your Discord account can press these buttons too, until you stop the service on the
  machine itself. Leave them off if that is too much.

A merge never gets buttons. One of makiba's own stops that lets a file out or gives an agent more
gets none either, but for two that ask for a PIN once you have set one (below). What the secretary
asks you has them without a PIN, and there a yes can go far: to a design it may let tests be edited,
to a hold it may let work go on to a merge. Where makiba's data on a question is
missing or not known to kureha, or Discord refuses the layout of a DM, there are no buttons. A
question that could have them shows none in these cases too. The DM then names the command as before:

1. It has no frame of its own in the DM: a DM frames at most three new entries, and none whose
   number two of makiba's lists share.
2. The question, or what yes or no leads to, was too long to show whole, or makiba did not say it.
3. kureha could not protect makiba's person key from the AI at its start, for one because makiba's
   folder (`~/.config/makiba`) was not there; the log says so at the start. Make the folder, then
   start kureha again.
4. It comes back after being put off, and kureha does not have makiba's own words of it now, or you
   already pressed a button for this same question. A press the DM calls not sent does not count.

The morning list has no such buttons.

With the buttons on, an entry that makiba can explain further also has the blue button `もっと説明`,
even where it has no `はい` and `いいえ`. A press asks makiba for more explanation, once for each
version of a question, and answers nothing. When the explanation is there, the entry comes as a new
DM with the explanation open to read, and the older DM loses its buttons. An AI wrote the
explanation.

#### Answering with a PIN

Two of makiba's own stops can be answered from the DM with a PIN: copying a file you handed over to
a task (`transfer`), and letting the workers of a project read a path (`read_path`). Set the PIN in
a terminal of the machine kureha runs on:

```
kureha pin set      # 6 to 20 digits, typed twice, not shown; also changes it
kureha pin unlock   # turns the answer buttons on again after five wrong PINs
```

Entries that arrive after it have the buttons `はい（PIN）` and `いいえ（PIN）`, which open a form
for the PIN. Every other stop, and one of these two whose words kureha cannot show whole and exactly
as makiba wrote them, names the command as before.

- Five wrong PINs in a row turn off all answer buttons, also those without a PIN, and a DM tells
  you. Only `kureha pin unlock` or `kureha pin set` at the machine turns them on again.
- No DM sets, changes or shows the PIN. A DM of nothing but 6 or more digits is not recorded and not
  given to the AI while a PIN is set, since it may be the PIN typed in the wrong place.
- kureha keeps the PIN only as a salted, slow hash in its record.

What a PIN does not cover:

- Discord carries the form and shows the digits while you type. Whoever learns the PIN and holds
  your Discord account can answer.
- A program that already runs as you on the machine can change the record or run these commands.
- A short PIN can be found from a stolen copy of the record by trying them all. More digits help.
- After each right PIN of yours somebody else has four more tries. Each leaves a reply in the DM.
- Whoever holds your Discord account can turn the buttons off with five wrong PINs.

### Asking makiba for new work from the DM

Off by default. To turn it on, connect makiba, add `KUREHA_MAKIBA_REQUESTS=10` to the settings file and
restart kureha. The number is the most a day, a whole number from 1; begin with 10. It needs a makiba
whose `makiba request --help` says "Since makiba#2908": kureha looks at its start, and leaves requests off
without it. Any other value leaves them off too. `kureha doctor` says so in both cases. kureha cannot
see which makibad is running: after you update makiba, restart makibad (`makiba restart`) before you turn
this on, and take the line away before you go back to an older makiba. To turn it off, take the line away
and restart: cards that still wait end.

DM `makiba：` and what you want. kureha answers with a card that shows the whole text; nothing is handed
over until you press `この内容で頼む`, and then exactly that text, once.

You can also say it in everyday words, for example `READMEの導入を半分に短くしてほしい`. The AI that answers then
decides whether the same card comes below its answer, and nothing else of it: the card's text is your one
message as you wrote it, without characters that show nothing.

- The AI can miss a request, or show a card you did not want: leave that one, or press `やめる`. `makiba：`
  always brings the card, with no AI in between.
- Nothing of earlier messages is on the card. Say the whole wish in one message; if it is not clear by
  itself, the AI is told to ask.
- Such a message is part of the talk: it is in kureha's record, went to the model provider with the
  question, and can be in later ones. One that begins with `makiba：` is not. While this is on, each
  question also tells the provider that makiba takes work on your software projects.
- A reminder and a request in one message get a card each, the reminder's first. A message that kureha
  itself reads as a plain reminder goes to no AI, so a wish in it is not seen.
- A restart between the answer and its card loses the card. Write the wish again.

About what is handed over, either way:

- The text goes to makiba's secretary, an AI, and so to its model provider. The secretary may write
  Issues from it, and an Issue in a public repository can be read by anyone. Put in no secret.
- It is a wish and approves nothing. A running makibad with makiba#2908 starts no work on an Issue filed
  for it until you approve that at the machine. That the secretary files the Issue as one that came from a
  request is a rule it follows, not a lock.
- Every time kureha starts makiba's command counts toward the day's number, also when makiba refuses the
  text or its reply is lost. At the limit the DM says so and nothing is handed over.
- If the reply is lost, the DM says that it is not known whether the text arrived. Its button
  `同じ頼みごとをもう一度渡す` hands the same text over again under the same key, and makiba takes one key
  once. That counts toward the day's number too. kureha never does it by itself. The promise is that of
  one record of makiba: if that was lost or begun anew in between, a text can be taken twice.
- A stop ends every card that waits. Neither a stop nor a forget calls back a text that was handed over:
  it stays in makiba's record, with the model provider and in any Issue written from it.

What becomes of it comes back in the DM, as long as makiba's screen can be read, which kureha does once a
minute:

- The card says when makiba's secretary got the text and when an answer came.
- One DM brings the Issues it became, or the secretary's reason why there is none. So the name of an Issue,
  of a private repository too, and that reason go to Discord. No such DM approves anything.
- One DM says so when makiba holds the text and the secretary did not get it for
  `KUREHA_UNREADABLE_MINUTES`.
- The first start with a kureha that does this brings these DMs for earlier requests too, while makiba
  still lists them.
- Once, after your first request: look at a row of `model.requests` in `makiba screen model`. If its `state`
  is none of `waiting`, `taken` and `ended`, kureha cannot follow it and its card stays as it was.

Whoever holds your Discord account can do this too, with no PIN: hand over that many texts a day in your
name. That can fill your repositories, public ones included, with Issues written from their words, use
up makiba's AI, and try to talk the secretary into something. If the answer buttons are on, they can
also press yes to an ordinary question of the secretary's about such a request. kureha gives
them no way to approve the start of the work, a range or a merge, or to raise the number. They can also
undo a stop with `再開`: to shut them out, take the line away and restart, or stop the service, at the
machine.

### Keeping what you decided

DM `決めた：` (or `決定：`) and what you decided, for example `決めた：ごみは火曜の朝に出す`. The AI drafts what
was decided, the reason you gave, the last day it holds if you named one, and everyday words for it. A
card shows all of that. Press `残す` to confirm it or `残さない` to drop it. Nothing else confirms a decision.

- The AI is handed your message and the conversation before it, as for any other message, so
  `決めた：さっきの案で` works. No message gets a card without the word.
- The text of a decision never changes. If the draft is wrong, press `残さない` and say it again.
- A draft you do not press stays, marked as not confirmed. `kureha decisions` lists both kinds.
- A stop ends a draft that is still being written, but no card: you can press one while kureha is stopped.
- Read the card before you press: confirming makes the AI's words yours.

When you decide something again, kureha hands the AI the few confirmed decisions still in force that fit your
message, and the AI may say that the new one takes the place of one of them. The card then shows both whole
and has three buttons: `置き換える` keeps the new one and puts the old one out of force, `両方残す` keeps both,
`残さない` drops the new one and leaves the old one as it is. Nothing is replaced without that press.

- If the old one changed after the card was sent, or one of the two has passed its last day, a press on either
  of the first two changes nothing: the card is made anew and you choose again.
- A replaced decision stays readable, on its card and in `kureha decisions`, and does not come back by itself:
  not when the new one ends, and not when you forget the new one. To use it again, say it again.
- An answer is given from the new one, also when you ask in the old one's words, and the lines beneath it say
  which decision it replaced.
- One decision replaces one. When the AI names none, or both do not fit into one message, the card has the two
  usual buttons and both decisions stand.

Ask in the DM what you decided, in your own words, for example `ごみっていつ出すんだっけ`. kureha searches your
decisions for each message, hands the AI the few that fit best, and writes beneath the answer, under
`決めごとの記録から`, which of them it rests on: number, title, the day you decided, the DM it was made from,
whether you confirmed it, and its last day if it has one, to come or over. It says so when the record holds none for the question.
When the AI did not say what its answer rests on, all that it was handed is listed, also beneath other talk
if the search found something. Talk that the AI calls unrelated gets no such lines. When a decision that may
be in the answer was forgotten while the AI wrote it, the lines say so, beneath unrelated talk too, and that
decision is not listed.
`KUREHA_DECISIONS_FOUND` and `KUREHA_DECISIONS_CHARS` set how much is handed over.

- These lines say what the AI named, checked against what it was handed. They do not prove that the answer
  says what the decision says: the answer's words are the AI's. The text you
  confirmed is on the decision's own card in the DM; `kureha decisions` shows its number, title, state,
  dates and source, not the text.
- An answer without these lines names no decision; that does not show that none is in it. The AI can call an
  answer unrelated that repeats one, or repeat one from an earlier answer in the conversation when this
  search found nothing. And when nothing was found and the AI does not say what its answer rests
  on, kureha does not say "not found" by itself. When a part of an answer could not be sent, the lines are
  left out.
- When Discord refuses the layout of these lines, they come as plain text. The AI's own words can be made to
  look like that, so check a plain one with `kureha decisions`: it shows whether there is a decision with
  that number, title, state and dates, not whether the answer rests on it.
- "Not found" speaks of this one search. Ask with other words, or look at `kureha decisions`.

Whoever holds your Discord account can confirm a decision in your name. A decision approves, starts and
sends nothing.

### Opening the pages from another machine

The page links point at `127.0.0.1`. To open them on another machine of yours (here a Windows PC,
with kureha on a Mac), forward four ports to it over SSH. Do this only from a machine that nobody
else signs in to.

1. On the Mac, turn on System Settings > General > Sharing > Remote Login, for your account only.
2. In the settings file, add `KUREHA_PAGE_PORT=18787`, then restart kureha:
   `launchctl kickstart -k gui/$(id -u)/io.github.suisya-systems.kureha`
3. On the PC, add to `%USERPROFILE%\.ssh\config`:

   ```
   Host kureha-pages
       HostName <the Mac's name or address>
       User <your user name on the Mac>
       LocalForward 127.0.0.1:18787 127.0.0.1:18787
       LocalForward 127.0.0.1:18788 127.0.0.1:18788
       LocalForward 127.0.0.1:18789 127.0.0.1:18789
       LocalForward 127.0.0.1:18790 127.0.0.1:18790
       ExitOnForwardFailure yes
       ServerAliveInterval 30
   ```

4. Run `ssh -N kureha-pages` and leave the window open. Run it again after the PC restarts or
   sleeps. If ssh says it could not forward a port, click no link until it can. Open a link or
   press a button only while that window is still running. If you think another program on the PC
   got a link, restart kureha, which ends every link and open form.
5. In the DM send `画面` for a new link. A restart of kureha keeps the tunnel and ends every
   earlier link: close the old tabs, and open only links sent after the restart. The tunnel stays
   up even when kureha is not listening, so if kureha tells you a port is taken, open and send
   nothing on that page.

The PC forwards the same numbers kureha listens at. If one is refused or taken on either side,
choose another `KUREHA_PAGE_PORT` and change all four lines.

Never forward with `-g`, `GatewayPorts yes` or an address other than `127.0.0.1`: anyone on your
network could then reach the pages.

### Stop and resume

Send the DM `stop`, `停止`, `止めて` or `ストップ` (the whole message), or press the stop button.
kureha kills every running model call, cancels every waiting send and answers no more model work.
An answer to makiba you pressed is not sent either, unless it was already on its way.
It also has the outside program end every look-up under way, and does not wait for that. The reply says so
when kureha could not write this down: until it can, such a look-up can go on if kureha itself ends.
To open it again, send `resume` or `再開`, more than a second after the last stop: one sent before it, or
closer to it, leaves kureha stopped, and the reply says so. No look-up is started again, and kureha stays
stopped for as long as it cannot write down that those look-ups end. A restart does not resume it: send
`resume` once kureha runs again. To end the service:
`systemctl --user stop kureha.service`, or on macOS the `launchctl bootout` line that
`kureha service uninstall` prints.

After a break in which Discord did not keep what you sent, and at every start, kureha looks back through the
DM, at most 1,000 messages. A stop word there with no `resume` more than a second after it stops kureha
then, and the reply says when you sent it. A message you edited into `resume` does not count. It cannot find
a stop further back, one you deleted or edited into something else, or a stop button you pressed, and does
not tell you so: send the word again. Until it has looked, work goes on. If it cannot read the DM for
`KUREHA_UNREADABLE_MINUTES`, it tells you once, but not while it is stopped.

### Forget

```sh
kureha forget --source mail --ref '<the mail file name, without the ":" and what follows>'
kureha forget --before 2026-01-31T00:00:00Z
kureha forget --source calendar --ref <the ref that `kureha calendar` prints>
```

The first deletes a mail, its drafts and approvals, and keeps it from being read in again. A draft
of another mail that was written from it, or in a way of writing learned from it, is deleted only
while you have not approved it: an approved one stays. So does one older than kureha's record of
what a draft was written from. The answer counts what stayed.

If two of your mail folders hold different mails under one file name, kureha stores the second one
under that name with a suffix. The bare name then deletes nothing: it lists both, each with its
folder, its date and the command that deletes it. For the first one that command ends in `--exact`.
Once the first one is gone, the bare name still deletes nothing and lists what is left.

The third deletes an event with every earlier version of it, and a later change does not bring it back.
`kureha calendar` lists the events in the record. One occurrence of a repeating event is forgotten alone,
and an event moved to another calendar is another event. The copy in the file of `KUREHA_CALENDAR` and the
event in your calendar stay: kureha cannot write there.

The second command deletes your DM conversation said before that time, and every reminder you asked
for before it, also one whose time has not come, which is not told any more, and one you marked done,
whose words kureha keeps until then. One you deleted in the list goes too, and every card that would
correct one of them, whenever you asked for that. A morning list that names one is emptied in the record, and made
again without it if it was still to be sent; one being sent at that moment can still arrive, and the
answer says so. It also empties the "about
you" proposals that wait for your confirmation when a message they were made from is deleted, or when
kureha cannot tell that it is still there, so a proposal can go early; what you confirmed stays. If
you ran it with an older kureha, run it once more: proposals left from then go too.

None of them reaches the daily copies, DMs already in Discord, or what the model provider received; the answer lists what
was handed over.

`kureha forget --before` also empties the text of each request you made before that time, and ends its
card if you had not pressed it. A request being handed over at that moment is left, and the answer names
it: run the command again a minute later. A text that was handed over is not called back: kureha cannot
delete it at makiba, or in an Issue made from it, and the answer lists these requests. Nor does it reach
the daily copies and those made before a change of the record's form, your own message in Discord, the DM
that said that it is not known whether a text arrived (it shows the beginning of the text), the DM that
brought the answer (the secretary's reason can repeat what you asked for), or a card that
kureha cannot edit because Discord's answer was lost when it was sent: such a card can be the only one you
see, or stand beside a newer one. Every other card is edited while kureha runs, and keeps the text for as
long as Discord does not take the edit. `kureha forget --source` does not look into requests, also when
you copied words of that mail into one.

A decision made from the conversation goes with it, also when only one of the messages it was made from
does. If one you confirmed would go, `kureha forget --before` deletes nothing at all: it shows the number
and the title of each and the command to type, which ends in `--and-those` and a code. The code stands for
exactly those decisions and that time; if they changed since, it shows them again. Drafts you did not
confirm go without a question, and the answer names them. Until you type the second command, the command
ends with an error, so that a script notices.

`kureha forget --decision 12` is for decision 12, confirmed or not; `kureha decisions` shows the numbers. It
deletes nothing yet: it shows the title, what was decided and the days of the decision that has the number
now, names the drafts that would go with it, and gives the command to type, which ends in `--this` and a
code. The code stands for exactly these decisions. If they changed since, or the number is another
decision's after an older copy of the record was put back, nothing is deleted and you are shown what is
there now. If you confirm decision 12 itself in between, the code still counts; if you confirm a draft that
would go with it, the code no longer does. Until you type the second command, the command ends with an error
here too. The conversation the decision was made from stays.

With a decision, by either command, goes every answer of kureha's in the record that was written with it at
hand, or with such an answer in the conversation before it: each may hold its words. An answer still being
written then is sent, says so, and is not recorded. A later decision made from a conversation with such an
answer may hold the words too. If you confirmed one like that, nothing is deleted yet: the command names them
and gives two ways to go on, each with a code, in place of `--this`. `--and-those` deletes them as well;
`--keep-those` keeps them and deletes the rest, and the answer then names the ones kept, which may still hold
what you forgot. The same goes for a later decision that was drafted with the forgotten one at hand, so for
one that replaced it.

What neither command reaches: the daily copies and those made before a change of the record's form, your
messages and kureha's answers in Discord, what you wrote of the decision yourself in the DM (until
`forget --before`), the words of a reminder you asked for, what the model provider received (the answer of
the command counts these calls), and a card that kureha cannot edit, of which one DM tells you.

## The week's numbers and other commands

Commands you run by hand use your shell's environment, not the settings file (`kureha week` is the
exception for `KUREHA_MAIL_SELF`, `KUREHA_TIME_ZONE`, `KUREHA_MAKIBA` and `KUREHA_MAIL_DIR`, and
leaves out the lines of what is not connected unless the week holds something of it; `kureha decisions`,
`kureha calendar` and `kureha forget --decision` are for `KUREHA_TIME_ZONE`; `kureha talk` takes the record and all it needs from
there). If you set `KUREHA_DB` or anything else
there that a command needs, load the file first, as in
`(set -a; . "${XDG_CONFIG_HOME:-$HOME/.config}/kureha/env"; set +a; kureha spend)`.

| Command | What it prints |
| --- | --- |
| `kureha week [--json]` | The last seven days: drafts approved, edited, dismissed or left, mail missed, unused days, approvals per kind, makiba's times |
| `kureha spend` | Today's and this month's model spend, with the caps |
| `kureha sends` | The recorded (dry-run) sends |
| `kureha checks` | What each draft check refused, and how often you sent it unchanged anyway |
| `kureha ready` | Whether kureha has run long and well enough on the targets below. It counts makiba's entries only |
| `kureha decisions` | What you decided, confirmed or not; see "Keeping what you decided" |
| `kureha calendar` | The events in the record, each with the ref to forget it by; see "Forget" |
| `kureha talk` | Whether the permission to ask an AI outside is in force, or why not; see "Permitting talk with an AI outside" |
| `kureha folders` | The folders kureha keeps the model out of, and how to take back one recorded by mistake; see "Taking back a folder recorded by mistake" |
| `kureha order` | makiba's pending entries, ranked by what they unblock |
| `kureha events [--since <time>]` | What kureha did |

## Other settings

All are optional.

| Setting | Default | Meaning |
| --- | --- | --- |
| `KUREHA_PAGE_PORT` | the system picks | First of the four ports on `127.0.0.1` the pages listen at (screen, about you, approval, ways of writing), 1024 to 49148 and none a browser refuses; see "Opening the pages from another machine" |
| `KUREHA_MAKIBA` | decided at each start | `on` connects makiba, `off` turns it off; see "makiba (optional)" |
| `KUREHA_ANSWER_BUTTONS` | off | `on` puts yes and no buttons on the DM of a makiba entry; see "Answering makiba from the DM" |
| `KUREHA_MAKIBA_REQUESTS` | off | The most requests a day the DM may hand to makiba, a whole number from 1; see "Asking makiba for new work from the DM" |
| `KUREHA_DESK` | none | The command of the outside program that looks into questions, as a JSON array of texts. Leave it unset until a first trial can begin; see "Asking to look something up", "The outside program's folder" and "The limits of a look-up" |
| `KUREHA_DESK_DIR` | none | That program's own folder and no other, a full path; the model's process cannot read it. Needed with `KUREHA_DESK`. A folder named here once stays closed to the model, also after the setting is gone, until you take it back with `kureha folders`. When kureha cannot keep the folder closed it runs without a model; see "When kureha runs without a model". Put no key in it before the steps of "The outside program's folder" |
| `KUREHA_LIST_TIMES` | `09:00` | Morning list times, `HH:MM` separated by commas |
| `KUREHA_TIME_MORNING` | `09:00` | What `朝` means when you ask to be told of something, `HH:MM`. A change counts for what you ask from then on. Each of these four must be later than the one before |
| `KUREHA_TIME_NOON` | `12:00` | The same for `昼` |
| `KUREHA_TIME_EVENING` | `17:00` | The same for `夕方` |
| `KUREHA_TIME_NIGHT` | `20:00` | The same for `夜` |
| `KUREHA_TIME_ZONE` | the system's | IANA name, such as `Asia/Tokyo` |
| `KUREHA_NON_URGENT_CAP` | 3 | Morning lists and returns of put-off entries a day. A list that names a reminder of yours comes all the same, and one of reminders alone is not counted |
| `KUREHA_MAIL_MINUTES` | 5 | Minutes between reads of the mail folders |
| `KUREHA_MAIL_WINDOW_DAYS` | 30 | Older mail is not read in |
| `KUREHA_MAIL_SILENT_HOURS` | 24 | Hours with no new mail before a DM asks you to check the fetching program |
| `KUREHA_MAIL_STATUS` | none | The file in which the fetching program says how its runs went, a full path; see "Mail folder (optional)" |
| `KUREHA_CALENDAR` | none | The file with the events that another program fetched, a full path, in a folder of its own; see "Today's events in the morning list (optional)" |
| `KUREHA_STALE_MINUTES` | 60 | Minutes a source may go unread before you are told |
| `KUREHA_AWAITED_DAYS` | 3 | Days without an answer before a thread is listed as awaited |
| `KUREHA_BODY_DAYS` | 30 | Days after which a mail body is emptied, and the text of a request, counted from when it came to its present state. A request you have not pressed by then ends |
| `KUREHA_UNREADABLE_MINUTES` | 10 | Minutes makiba, a folder or the DM, when kureha looks back through it, may be unreadable, or a request of yours may wait at makiba for its secretary, before you are told; the same for the outside program of look-ups, when it cannot be read or its service does not run |
| `KUREHA_STALLED_HOURS` | 72 | Age at which a pending entry is marked as stalled |
| `KUREHA_HISTORY_TURNS` | 10 | Earlier DM turns the model is given |
| `KUREHA_HISTORY_CHARS` | 4000 | Their length at most, in characters |
| `KUREHA_DECISIONS_FOUND` | 3 | The most of your decisions the model is given with a message, 1 to 10; see "Keeping what you decided" |
| `KUREHA_DECISIONS_CHARS` | 4000 | Their length at most, in characters, from 1080, the longest one there is: each is given whole |
| `KUREHA_READY_TOLD` | 20 | `kureha ready`: entries told at least |
| `KUREHA_READY_LOST` | 0 | `kureha ready`: entries lost at most |
| `KUREHA_READY_RESTARTS` | 3 | `kureha ready`: restarts survived at least |
| `KUREHA_READY_MEDIAN_SECONDS` | 120 | `kureha ready`: median time to tell, under |

### The limits of a look-up

With `KUREHA_DESK` set, these seven are all needed: kureha has no value of its own for any of them. With
it unset, none is asked for, and `調べて：` is an ordinary message.

| Setting | First value to set | How it is written | Meaning |
| --- | --- | --- | --- |
| `KUREHA_DESK_JOB_MINUTES` | `20` | whole minutes | Time for one look-up |
| `KUREHA_DESK_JOB_COST` | `1.00` | an amount, at most 6 decimals | Cost of one look-up |
| `KUREHA_DESK_WAIT_HOURS` | `24` | whole hours | How long a question of the outside program waits for you |
| `KUREHA_DESK_MONTH_COST` | `30.00` | an amount, at most 6 decimals | Cost of all look-ups in a calendar month |
| `KUREHA_DESK_CURRENCY` | `USD` | three capital letters | The currency of the two amounts |
| `KUREHA_DESK_STOP_WORK_MINUTES` | `30` | whole minutes, more than `KUREHA_DESK_JOB_MINUTES` | When kureha itself ends a look-up, by the time it worked |
| `KUREHA_DESK_STOP_HOURS` | `26` | whole hours, more than `KUREHA_DESK_WAIT_HOURS` and `KUREHA_DESK_JOB_MINUTES` together | When kureha itself ends a look-up, by the time since it was handed over |

One that is missing, zero, negative, too large or not written this way turns look-ups off, and so does
a `KUREHA_DESK` that is no such array. kureha starts all the same, and mail and everything else go on;
its log and `kureha doctor` name the setting. A change counts after a restart. To turn look-ups off
on purpose, take `KUREHA_DESK` away.

What a look-up cost is what the outside program says: kureha cannot check the figure. One under way counts
in the month with its whole limit, a finished one with what it really cost. Only look-ups in the currency
set now count: after a change of `KUREHA_DESK_CURRENCY`, what was spent in the old one no longer counts
in the month, until you set it back.

### The outside program's folder

`KUREHA_DESK_DIR` names a folder that will hold a key. kureha keeps the model out of every folder its
record knows, and a start writes the folder there first of all (not a start that ends because
another bot holds the record, or because that cannot be checked: it writes nothing; see "One bot on
a record"). **Put no key in before you have seen
that the record knows the folder:** otherwise a model may read the key once the setting is taken away or
a link on the path is turned.

1. Make the folder, and leave it empty.
2. In the settings file, set `KUREHA_DESK_DIR` to the folder's full path and, if it is not there,
   `KUREHA_DB` to the full path of the record you use (the `database` line of `kureha doctor` shows
   your shell's). Change a line that is there; leave **exactly one line of each**. Of two, the service
   takes the last, and the signs in step 5 would speak of that folder. Neither path may hold a backslash,
   a quote mark or a control character (a tab, for example), or begin or end with a space: the settings
   file reads these differently from how they look, and the signs could then speak of another folder.
   Give such a folder another name first. Write each line with no space after the `=` or at the end: the
   `desk folder` line of `kureha doctor` says `WARN` and names the setting when a line is not read as
   written or holds a control character.
3. Run `kureha service install` again, and the lines it prints.
4. **Restart the computer**, and log in. Nothing less is sure: a kureha that ran before the folder was
   written, also one started by hand, does not refuse it to the model, a model process can outlive the
   kureha that started it, and neither of the signs in step 5 shows that one is left.
5. Look for these two signs. Both must be there, **with the same number** (`照合番号`):
   - The log of this start says `調べもの係のフォルダは、この kureha の記録にあります`. Read the last such line,
     from after the restart: `journalctl --user -u kureha.service`, or on macOS
     `~/Library/Logs/kureha/kureha.log`. Its end names the start it is of: the time (`起動した`) must be
     after the restart, and the process (`プロセス`) the one number that `pgrep -f 'kureha bot'` prints,
     which is the kureha that runs now. With another number, or more than one, the line does not count.
   - `kureha doctor` has a line `ok   desk folder:` that names the service (`サービス`), and no
     `desk folder` line says `WARN`.

   If you changed any setting after the restart of step 4, or kureha was started again since, by you or
   by itself, the line in the log no longer counts, also when the numbers match: do steps 2 to 5 again.
6. Make the key's file **new, inside the folder that the line of step 2 names**, with an editor or by the
   outside program itself. Make any folder for it there too, new. The model can read what lies outside, so:
   - Never move a file or a folder in, also not an empty folder, and hard-link no file there. On Linux what
     was there when kureha started can still be read by the model after it is moved in, with all that is
     made in it later. If something was moved in, take it out and make it new.
   - Put no link there in place of the key's file or of a folder for it: what it leads to is outside.
   - Leave no copy anywhere else: not in a backup or swap file of the editor, not in a command you type
     (the shell keeps it in its history), not in a synced folder, a backup or a snapshot of the disk that
     is mounted. Mount or share the folder at no second place.

**While a key is in the folder**, do not move or rename the folder or one above it, and turn no link on
its path: until the next start the model could read the key at its new place. Take the key's file away
first, and do steps 1 to 6 for the new place with a new key. Start no kureha that uses another record
(`KUREHA_DB`, or an old copy put back) or that is older than this part of the README: it does not know the
folder.

If you start `kureha bot` by hand, its first lines are the terminal's, and the line of doctor is the one
that names your shell (`このシェル`), in a shell with the same settings.

If a sign is missing, or the numbers differ, put no key in. The start says why it could not write the
folder (`調べもの係のフォルダを記録できませんでした`), and doctor what to do. If a key went in all the same, or
one of the things above was done with it, take the key as one that was read: take it away, do the steps
again, and put in a new one.

Do steps 2 to 5 again before a key goes in whenever you move the folder or make it anew, turn a link on
its path, change `KUREHA_DB`, put back an old copy of the record, or update kureha (the number may change
with it). On Linux doctor reads the service's files on the disk and does not ask systemd, so the line in
the log is the one that speaks for the service that runs.

A folder that holds your model's command, the token, the temp folder, the record or your home is refused
and not written. While the command is missing, as during its update, each folder of `PATH` where it could
be counts as its place. If one of those settings was wrong at a start, kureha could not know that and may have
written the folder: then it runs without a model until you move that thing out of it or take the folder
back, as follows.

### Taking back a folder recorded by mistake

kureha keeps the model out of each folder in its record, and no setting changes that. If one is there by
mistake, such as a folder that holds your model's command, you can take it out of the record, at a terminal
of the computer kureha runs on:

1. `kureha folders` lists the folders, each with a number. It changes nothing.
2. `kureha folders --open 1` shows what is in folder 1, files that only you can read first, and gives a code. It
   changes nothing either.
3. Look for yourself that no key and no mail is in it. kureha cannot tell a key from another file. If there
   is a key, withdraw it where it was issued and delete its file first.
4. Stop kureha, and type the command with the code that step 2 gave: `kureha folders --open 1 --code <code>`.
5. Start kureha. From then on the model can read what is in that folder, and what it reads can go to the
   model's provider, which cannot be taken back.

The code holds for what you were shown. When a file came or went since, the path leads to another folder,
or the record changed, nothing is done and you are shown the folder again. kureha does not notice that a file
which was there already has new content. If a folder above it is on a disk that you mount and take away, have
the disk mounted as it usually is: kureha shows what is at the path now, and the model can read what is there
later. Any program that runs as you can type these commands too, an AI
agent in your shell included: type the last one yourself.

Every other folder of the record stays closed, also one inside the folder or around it. kureha does not take
back:

- a folder that `KUREHA_DESK_DIR`, `KUREHA_MAIL_DIR` or `KUREHA_CALENDAR` still names, in your shell or in
  the service's settings: put the setting right first;
- any folder while it cannot tell the service's settings: the command says what to mend;
- a folder in which something was handed to the outside program;
- a folder with something mounted on it or in it, or, on Linux, one that a mount shows at a second place;
- a folder it cannot list whole within a minute: move the command out of it instead.

The commands use the record that `KUREHA_DB` of your shell names, else the service's, and show its path.

### When kureha runs without a model

When kureha cannot keep the model out of the outside program's folder, a mail folder, the calendar's, or one its record
knows, it starts all the same and runs no model until the next start. A DM says why and what to do, once for each
reason until a start has a model again; a message to kureha is answered with the same; and `kureha doctor`
has the line `FAIL last start`. None of these names the folder's path; kureha's log does.

- What stops: answers to your messages, judging whether new mail needs a reply, and drafts.
- What goes on: reading mail, pending entries, the morning list, what you put off, approved sends, the
  answer buttons, the pages, backups, stop and resume. A resume word does not bring the model back.
  The DM names only what is connected.
- Mail that comes meanwhile is judged after a start with a model, but not a mail whose date is more than 7
  days back by then.

To repair it, first take a key in the outside program's folder away. Then do what the DM says and restart
kureha. For a folder that is in kureha's record a change of `KUREHA_DESK_DIR`, `KUREHA_MAIL_DIR` or `KUREHA_CALENDAR` repairs
nothing, since kureha keeps the model out of every folder in its record: move what is in the way out of
that folder, or put back or take away the link or mount on its path. Then do the steps above again before a
new key goes in. If the folder was recorded by mistake, see "Taking back a folder recorded by mistake".

A recorded folder can also be in the way when it holds a folder that stands in `PATH` before the one your
model's command is in, since the command could come to be there. Then write the command's full path as the
first word of `KUREHA_MODEL`, take that folder out of `PATH`, or take the recorded one back. While the command
is found nowhere, every folder of `PATH` counts in this way, until the next start that finds it.

For a mail folder with a name or a place kureha cannot close: stop kureha, move the mail to a folder of its
own with a plain name (move it, leave no copy), write that path into `KUREHA_MAIL_DIR`, here and in the
fetching program, and start kureha. **Do not take the setting away instead:** such a folder is not in
kureha's record, so the model would run and could read mail in it. The same goes for the calendar: move its file to
a folder of its own and write the new path of the file into `KUREHA_CALENDAR`.

When another file cannot be kept from the model either, such as the token, `kureha bot` does not start, as
without such a folder. Whether the model's network can be bounded is not tried in a run without a model: if
that is wrong too, the next start, with the folder repaired, stops and says so.
