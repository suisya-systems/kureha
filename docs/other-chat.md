# The chat the person talks in can be another than Discord (kureha#364)

Status: a design, approved by the person on 2027-01-01 with Q1 to Q5 answered as recommended. NOT a description of what
is built: nothing of it is, and which chat comes second is not chosen. Written against 28cd485.

**Not settled yet:** the part on a gap in the connection (section 3, and slice 6) was corrected after the last design
review, and no design review has read those corrections. The review of this document as a change found further holes in
it, one after the other, and each was closed in the text; there may be more. It is settled only in that slice's own
reviewed design. Four smaller corrections had no design review either: that another person in Discord is a change, and
that only a `再開` sent after a change opens the gate (both section 5, slice 4); that `approval.rs` writes the word
`chat_button` (section 4, slice 4); and which reminders slice 7 has.

What a later slice needs is settled here as far as it decides what the person gets. Each slice has a design of its own
before it is built.

## 0. In everyday words

**What changes for you now: nothing.** kureha goes on in Discord, with its record and settings.

**If you choose a second chat later**, one setting at the machine says which chat kureha speaks in. It speaks in
one chat at a time. After a change it starts stopped, tells you so in the new chat, and goes on when you send `再開`.

**What stays as strong in Slack:** only your own direct message is listened to; approvals are bound to the text you
saw; "stop" works without AI; an old or repeated button does nothing (an old stop button still stops). For repeated
presses a trial has to show it first (section 3).

**What does not:**

- **The PIN is not offered in Slack.** Slack has no field that hides digits, and its own rules say an app must not ask
  for passwords in a form. The few makiba questions that need the PIN are answered at the machine.
- **The owner of the workspace may be able to read the DM**, by an export, and edited messages can be kept there. So
  it should be a workspace that you alone own. kureha cannot check that.
- **What you write while the connection is down is not carried out.** When it is back, kureha is to look for a "stop" in
  it before anything goes out, to stop when it cannot be sure, and to ask you to send the rest again. This part is not
  settled yet. Even so it cannot find a stop that you deleted again, one sent in a thread, or a press on the stop button.
- **A stolen connection key** lets a thief receive part of what you write and press, a stop too.

**What it costs:** nine further slices and one trial with a real Slack workspace, before the second chat is as good
as the first; and after that two chats to keep working. Nothing of it is built until you choose a chat.

### The person's decisions (2027-01-01)

| | Question | Decided |
| --- | --- | --- |
| Q1 | Is the part that joins a chat kept inside kureha? | Yes. Outside, that program could press your buttons (section 1) |
| Q2 | One chat at a time? | Yes (section 5) |
| Q3 | In Slack, is the PIN left out, and what needs it answered at the machine? | Yes (section 3) |
| Q4 | Is Slack meant only for a workspace that you alone own, said in README, since kureha cannot check it? | Yes (section 3) |
| Q5 | Is nothing built before you choose the chat? | Yes (section 7) |

## 1. What goes outside kureha: nothing of it

A press is known to be the person's only because the chat said so over a connection that kureha itself opened with its
own key. Slack says so in these words: with Socket Mode there is "no need to verify or validate inbound events,
because you're receiving the events over a pre-authenticated WebSocket" ([S1]). Whoever holds that connection can
say "the person pressed yes", and nothing in the press lets kureha check it.

| | A. Inside kureha (today's way) | B. A program outside carries everything | C. Outside carries words; approvals only on the page at the machine |
| --- | --- | --- | --- |
| Approval buttons | As strong as today | The program can press any of them. kureha cannot tell | Strong, but none in the chat: no approving from a phone |
| The PIN | In Discord as today | The program reads the digits and can use them again | Not in the chat at all |
| "Stop" | As today | The program can hold it back, or be dead | The same as B |
| Who listens to whom | kureha checks each event | The program decides what kureha hears | The same as B, for words: it can write "決めた：" in your name |
| Chat's key | In kureha, kept from the model child | In the program, which runs as the same user | The same as B |
| Size of kureha | One file more for each chat | Smallest, but a new protocol with a guard on it | Small |

**B with a signature (B2).** When Slack sends to a web address, it signs each request, with a time that is refused
when more than five minutes off ([S2]). If the program passed the request on untouched and kureha held the signing
secret, it could not forge a press. It could still read the PIN and withhold a stop, and it needs an address open to
the internet. That is more to run and still weaker than A.

**Chosen: A.** It fits the direction "small kureha, the rest outside": that direction's rule on keys for outside systems
leaves the chat out by name (kureha#361), and approving is one of the things that stay inside. What keeps kureha small
is that a chat part is one file that decides nothing, as `src/bot/discord.rs` is today.

## 2. Where the joint lies, and who knows Discord today

The joint is there: the trait `Discord` (`src/bot/mod.rs`), with everything outside it done by
`src/bot/discord.rs`. Calls go through two wrappers, `Bounded` (length) and `Lived` (the record's life on every
button). Events come in as `Incoming`, which names no type of the library. 33 files of `src/` name the trait, most only
to call it, and 120 files of `tests/` stand in for it.

These know more than the name:

| File | What of Discord it knows | What it needs instead |
| --- | --- | --- |
| `src/bot/discord.rs` | Everything; it is the part | Stays. It also draws the plain type below |
| `src/bot/mod.rs` | The trait's name; `MESSAGE_LIMIT` 2000; `Config.person` is a Discord number | The name `Chat`; the limit asked of the chat; the number stays (section 4) |
| `src/bot/layout.rs` | Builds Discord's JSON (types 1, 2, 10, 14, 17, 24) in `text_display`, `separator`, `frame`, `folds`, `button_rows`; reads it in `measure`, `ids`, `readable`; its limits; backslash escapes; the marks `## `, `-# `, `**`, `> `; `button_style` in Discord's numbers | One plain type of its own: text, line, frame with a tone, folds, buttons with a look. Text as runs that say "kureha's" or "from outside", so that each chat escapes in its own way. Limits asked of the chat |
| `src/bot/layout/sheet.rs`, `said.rs`, `request.rs`, `look_up.rs`, `decision.rs`, `remembered.rs`, `src/bot/layout_morning.rs` | The same pieces, limits and marks, by the functions above; colours as numbers | The same type; tones by name |
| `src/gate/life.rs` | Walks the JSON for `custom_id`; "Discord's ids grow with time" | Signs the buttons of the plain type; the highest id by channel (section 4) |
| `src/bot/bound.rs`, `src/bot/notice.rs`, `src/bot/notify.rs`, `src/bot/approval.rs`, `src/bot/text.rs`, `src/gate/gate.rs` | The limit of 2000, each its own constant but `gate.rs`, which takes `bound.rs`'s | One limit, of the chat |
| `src/bot/stop.rs`, `src/gate/card.rs`, `src/bot/remind.rs` | 3 seconds for answering a press, each its own constant; `mod.rs` has 3 seconds for a layout | One time, of the chat. Slack's is 3 seconds too ([S3]) |
| `src/bot/event.rs` | `guild`; `InteractionRef` (a number and a short-lived word) | "Not the person's DM"; the same two fields serve |
| `src/bot/filter.rs` | A guild means "no DM" | Stays the one place that decides; section 3 says what Slack's part hands it |
| `src/bot/answer.rs` | The PIN's form; a form can only be the first answer to a press | Asks the chat whether it can take a PIN (section 3) |
| `src/bot/remind.rs` | The form with two fields; the newest press by the highest number | The form is in Slack too; numbers as in section 4 |
| `src/bot/outbox.rs` | `open_dm`; a layout that was refused is sent as plain text | Nothing: both are in the joint |
| `src/store.rs`, and `src/bot/approval.rs`, which writes the word | `by IN ('discord_button', 'screen')` in `approval` and `track_record`; numbers for channel, message and press | Section 4 |
| `src/bot/isolate.rs`, `src/bot/isolate_macos.rs`, `src/bot/desk_folder.rs` | The one token file that is kept from the model child (`config::token_path`) | The key files of every chat (section 3) |
| `src/bot/config.rs`, `src/doctor.rs`, `src/main.rs`, `src/error.rs` | The token's setting and file, the user id, which part is started | The setting `KUREHA_CHAT`, and the names by chat |
| `src/bot/text.rs`, `src/forget.rs`, `src/bot/pin.rs` (the words of `kureha pin set`) | The word "Discord" in texts the person reads | The chat's name as a hole; for the PIN in Slack, other words (section 3) |
| `tests/sender.rs` | `src/bot/discord.rs` as the one file that may reach the network, and the crate `serenity` | One file more for each chat part |
| `README.md`, `docs/release.md`, `scripts/release-check.sh` | Set-up, what leaves the machine, the token of the check | README by chat (slice 9); the others stay |

**No existing test has to change for the drawing.** 43 files of `tests/` read the laid-out message as Discord's JSON,
many of them on the trust list. So the plain type is turned into JSON in the last wrapper before the chat, by the chat's
own `draw`; what reaches a stand-in of the tests is `Laid.components` as today. `draw` has Discord's as its default, and the
name `Discord` stays as another name of the trait `Chat` for the tests. The same tests so hold that nothing changed.

What the joint must carry, by kind:

| | Discord today | Slack, by its documents | In the joint |
| --- | --- | --- | --- |
| Buttons | 5 in a row, label 80 | 25 in a block, label 75, an id of 255 ([S4], [S5]) | Labels are cut by the chat's limit. No label of kureha's may depend on its end |
| Forms | Opened as the first answer to a press | Opened with the press's `trigger_id`, which expires in 3 seconds and works once ([S3]) | As today |
| A message edited later | Yes | Yes, its own messages; `edit_window_closed` when the workspace's settings forbid it; text up to 4,000 ([S6]) | As today: an edit may fail for good. Nothing counts by what a card shows, only by the record |
| Layouts | Frames with a colour, folds | Blocks: 50 a message ([S7]); 3,000 characters a section, which Slack may fold behind "See more" unless `expand` is set ([S8]). A container that folds, in messages ([S9]). A colour only on old "attachments", which Slack advises against ([S10]) | The tone is said in words already; the colour may be missing. A draft to approve always goes with `expand` set |
| Link previews | Turned off by a flag | `unfurl_links` and `unfurl_media` false when sent ([S11], [S12]). The page on editing lists no such argument ([S6]) | "No preview" is the chat part's duty. Whether an edit can bring one in Slack is for the trial |
| Words from outside | Escaped with a backslash | `&`, `<`, `>` are replaced ([S13]); a text of type `plain_text` "shows the text as written" ([S14]) | In Slack they go only as `plain_text`. That is why text must come as runs, not as one marked string |
| Time to answer a press | 3 seconds | 3 seconds ([S3]) | As today. In Slack the answer is a new message; the pages read name no sign of "thinking" |

**No general frame.** There is one trait and one plain type for a message. The core asks a chat two things besides its
limits: "can you take a PIN?" and "has all been heard?" (section 3). No plug-ins, no list of features, and no chat chosen
while kureha runs.

## 3. Slack, from its own documents

Pages were read on 2027-01-01 by a reader program; the quotes are as it gave them. **unread** marks what rests on no
page that was read. The host `slack.com` answered its help pages with "429 Too Many Requests". `docs.slack.dev` was
readable. Nothing was tried against Slack.

**The way in: Socket Mode.** kureha opens the connection, so no address is open to the internet ([S1]). It needs an
app-level key with `connections:write` ([S15]) and a bot key. Slack does not list such apps in its public marketplace
([S1]); the person makes their own app, as with Discord.

**How a press is known to be the person's.** The press carries `user`, `team`, `channel` and `container` ([S16]).
kureha takes it only when all three hold: the user is the one in the settings, the team too, and the channel is the one
Slack gave when kureha opened the DM with that user (`conversations.open`, [S17]). The comparison is in `filter.rs`. A
form that comes back names no channel ([S18]), so it is taken by user, team and its one-time ticket, which kureha
keeps in memory, as today. Messages: the same three, `channel_type` `im` ([S19]), nothing with a subtype and nothing
with the mark `edited` ([S21]): no bot's message, and no message that was changed after it was sent.

**Threads.** kureha writes none and reads none: `conversations.history` sends the reader to another call for the messages
of a thread ([S20]), so they would not be seen after a gap. A message in a thread does nothing and gets this answer:
`スレッドの中のメッセージは読みません。スレッドの外に送ってください。` One exception, on the safe side: a stop word in a
thread stops kureha when it arrives. How a thread's message shows itself is for the trial.

**A forged press.**

| Who | What they can do | Against today |
| --- | --- | --- |
| A stranger in the workspace | Nothing: another user, another channel | The same |
| Whoever holds the bot key | Write into the DM as kureha, with a button. A press on it reaches kureha, which refuses it without the record's life and a name it knows. But a bot can read its DMs ([S20]), so the thief can copy real ones | The same as with Discord's token |
| Whoever holds the app-level key | Open a further connection. Slack allows 10 and "each payload may be sent to any of the connections" ([S1]). So they **receive part of what the person writes and presses, a stop too**, and kureha does not. Nothing read lets them send kureha a press | **Worse than Discord**, by the documents |
| Whoever can change the app's settings | **unread** who can. They could point presses elsewhere | Not known |
| Whoever holds the person's Slack account | Press as the person | The same as with Discord. Whether a workspace's owner can take a member's account over is **unread**, which is one more ground for Q4 |

**The keys.** Both are files that only the person can read (`read_token`), and both are kept from the model child. Today
the isolation is given one path, Discord's token, which must exist. The key files of the chat in use go that way. Those of
the other chat may not exist, so they are protected by folder and name, there or made later, as makiba's keys are already
(`makiba_keys.rs`). So an installation with one chat alone starts as today. Two kurehas with one app would each get only
part of the events; `README.md` is to say so (slice 9).

**A repeated press.** Each delivery has to be acknowledged, "so that Slack knows whether to retry" ([S1]). When and how
often Slack repeats one in Socket Mode is not on the page. No field is documented as the id of a press: `action_ts`
stands only in the examples ([S16]). So the design holds on two legs:

1. The press is known by its `action_ts`. The trial has to show that a repeat carries the same one. If it does not,
   slice 8 is not built as written.
2. What counts stays once by the record, whatever the chat repeats: one answer for an entry and version, one
   approval for a draft, one press for a card of a request.

A press is refused, except "stop", when its `action_ts` is more than 60 seconds away from now, or lies before the last
new connection after a gap (the mark `heard`, below): a yes given before a break is not acted on later, however short the
break was. The reply: `このボタンは、押されてから届くまでに時間がかかりすぎたため、何もしていません。もう一度押してください。`

**A form** carries no `action_ts` ([S18]). It counts with the number of the press that opened it, which changed nothing
itself. Its ticket works once, so a repeat does nothing, and every open ticket ends when a gap begins. A later press on the same reminder wins over a form sent after it.

**A gap in the connection** (not settled yet, see the status at the top). Slack wants the connection renewed every few
hours ([S1]). kureha opens the new one before it leaves the old. A start, and every other break, is a gap. The rule for
it: **nothing of a gap is carried out, and where kureha cannot be sure, it stands stopped.**

1. **Nothing goes out yet.** The send gate runs by itself (`dispatch_due_with` in `src/gate/gate.rs`) and would send
   meanwhile. So every place that asks whether the gate is open also asks the chat whether all has been heard: the
   outbox, the sends that are due, the hand-over to makiba and to the outside program.
2. kureha reads the DM's history ([S20]), all pages of it, from the mark of the last finished read up to a fixed moment,
   that of the new connection. Messages it has taken already are left out.
3. Two things are looked for. **A stop:** a stop word, a message marked `edited`, since its first words are not kept in it
   ([S21]), or a history that Slack says is not whole (`is_limited`, [S20]). Any of these stops kureha, as a stop that
   arrives does. **`外に聞かない`:** it ends the permission to ask outside, as when it arrives.
4. Only when what was found stands in the record, or nothing was, the mark moves and "all heard" is said, in this order. A
   read or a write that fails leaves both as they were, is tried again, and is found again after a restart.
5. What arrives meanwhile: a stop and `外に聞かない` act at once. **A `再開` is never kept for later**: it does nothing and is
   answered `接続が戻ったところで、まだ確認中です。少し待って、もう一度「再開」と送ってください。` Any other press, and a form, is
   refused at once. Any other message waits for step 4 and is then taken in its order, unless it was sent before the fixed
   moment or a stop came: then it belongs to what is not carried out.
6. **After step 4 too, whatever the person sent before `heard` is not carried out when it arrives late**: no message, a
   `再開` least of all; no press, a yes least of all; and no form, since its ticket ended with the gap. A stop, by word or by
   button, and `外に聞かない` still act, whenever they arrive.

Then the person is told, when there was a message:
`接続が切れていたあいだのメッセージは、実行していません。必要なものは、もう一度送ってください。`, and after a stop:
`接続が切れていたあいだに「停止」があったか、確かめられないところがあったため、止めました。「再開」で動きます。`

What stays open, and is to be said in `README.md` (slice 9): a stop that was deleted again, or sent in a thread, during a gap; and a press on
the stop button in a gap, which no history holds. Whether Slack then shows the person an error is **unread**; the trial
looks. If it shows none, the text under the button says: `返事がないときは「停止」と送ってください。`

Discord's part always says "all heard", so nothing changes there. Today a due send does not wait for a lost connection to
Discord either. That is a follow-up of its own, to be settled before a real sender (phase 3).

**Who else can read the DM.**

- Edited messages: on paid plans, owners and administrators can have all versions kept; on the free plan only the
  last one is ([S22]).
- On the free plan messages go after 90 days or are kept for a year, as the workspace chose; on paid plans they stay as
  long as the workspace, by default ([S22]).
- Large plans let other companies' programs export messages through the "Discovery API" ([S22]). That page does not
  say whether DMs are in it.
- Whether and when an owner can export DMs: **unread**. A search result, not the page, says: on request to Slack on
  some plans, by themselves on the largest.
- Slack's audit logs "do not enable monitoring of message content" ([S23]).

So a DM in Slack counts as readable by whoever owns the workspace. kureha's DMs hold subjects, senders and drafts of
mail. In an employer's workspace that is a matter between the person and the employer, which kureha cannot settle: hence Q4.

`kureha forget` is weaker there: it takes the words off a card by an edit, and the workspace may keep the earlier ones.
The answer says so: `Slack では、書き換える前の文がワークスペースに残っていることがあります。kureha からは消せません。`

**The PIN.** Digits typed in a form are no message of the DM. But:

- Slack's page on forms says: "Users should **not** be prompted for confidential information like passwords within
  modals" ([S24]).
- No input field hides what is typed: the pages of the text and the number field list no such setting ([S25], [S26]).
- Whether Slack keeps what was sent in a form is on no page that was read.

So Slack does not give this guard, and by kureha#364's own rule the act is not offered. Such an entry has no yes and no
buttons. Its card says: `この判断待ちには PIN が要ります。Slack では PIN を受け取れないので、あなた自身のシェルでの「makiba answer」で回答してください。`
`kureha doctor` says, when a PIN is set and the chat is Slack:
`注意 PIN：Slack では使えません。PIN の要る判断待ちは、あなた自身のシェルで回答します。`
`kureha pin set` says before it asks: `いまのチャットは Slack です。PIN は Slack では使えません。Discord に戻したときに使います。`
A PIN that is set stays set, for a way back to Discord. Discord's own rules on passwords in forms were not looked into here.

## 4. What the record keeps that is Discord's

Kept today: the channel and id of messages (`notice_message`, `request`, `job_card`, `decision`), the numbers of presses
(`promise`, `person_action`, `approval`, `reminder_press`), the word `discord_button`, and the highest message id of the
record's life. No layout is stored as Discord's JSON: a notice's `layout` is kureha's own data, `shown` plain words.

Slack's ids are texts. They are kept so that **no column and no module above the joint changes its type**:

- **Messages and presses.** `ts` and `action_ts` are times with six decimals ("1503435956.000247"). Without the point each
  is a whole number that fits today's columns and grows with time, as Discord's ids do. So the last press of a reminder is
  the one pressed last, whatever the order of arrival. A value of another form is refused.
- **The channel** is a text that is no number. One small table, `chat_channel (id, team, outside, heard)`, gives it a number
  of kureha's. `heard` is the mark of the last finished read, moved by step 4 above, and set once by a change of chat
  (section 5). A channel without a row there is Discord's. Discord's ids of today are hundreds of times larger than these
  numbers, so the two do not meet. A row is never withdrawn, and no list shows it.
- **Messages taken**, `chat_taken (channel, message, at)`: asked when a message arrives and in step 2. A message is written
  there as it is taken, before its work. **A stop, and `外に聞かない`, are written in the same transaction that closes the gate
  or ends the permission**, so a kill in between leaves them to be found again. Rows older than 30 days go, and only
  those before `heard`. It holds no words and moves no mark.
- **The record's life** keeps the highest message id from before it, over all tables (`highest_message` in `life.rs`).
  Discord's are larger, so after a change every new Slack message would count as old, and its buttons would be dead
  after an edit. So the highest is taken over the messages of the channel in use alone.
- **The newest press of a reminder** (`reminder_press`) would refuse every Slack press for the same reason. A change of
  chat empties that table in its one transaction. A press from before is refused by its life already.
- **The person** in `Config` is a number too. For Slack, `filter.rs` gives the person's number for exactly the user in
  the settings, and for everyone else 0, which is nobody.
- **`approval.by` and `track_record.by`** get one more word, `chat_button`, which `approval.rs` writes for every chat but
  Discord. SQLite cannot change that check in place, so these two tables are made anew with their rows. That is the one
  risky step, and it is in no slice before a second chat is chosen.

An older kureha does not open such a record at all: it ends with "database has schema version N; this kureha knows up to
M". The way back is that of `docs/release.md`, section 5: with the copy made before the update.

## 5. One chat at a time

`KUREHA_CHAT` is `discord` or `slack`. Not set means `discord`, so an installation of today goes on as it is. An
unknown word ends the start with the reason.

Several at once would mean: each card in two places, of which one is always behind; a stop in one that the other must
show; and the weaker chat deciding how strong an approval is. Nobody has asked for it.

**A change** is made at the machine, with a restart. The record holds, as an event of its own, where it was last used: the
chat, the person's user id there, and for Slack the team. The start compares the settings with that; any difference is a
change, so also another person in Discord. **A record without the event** is Discord's, used by the person now in the
settings, unless it is plainly new (`is_new` in `put_back.rs`): a new one starts open in whatever chat is set. Another DM
channel in Slack, as after making the app anew, is a change too: kureha sees it once it has opened the DM, writes that
down and ends, and the next start is one after a change.

**One change is not seen.** A record of today does not hold whose it was. If the person's user id is changed together with
the first start that writes the event, kureha takes the new person for the one of before: nothing stops, and waiting sends
and approvals stay, as at such a change today. So that first start has to be made with the old settings; the release notes
of slice 4 are to say so. From then on the change is seen.

At a change the start does in one transaction what a start on an older record does today (`put_back.rs`), which has been
built and tested for this kind of question:

- a new life of the record, so that no button of before counts, also after a way back. **Stop is the exception, as
  today:** it carries no life, so an old stop button in Discord stops kureha again once Discord is back in use;
- waiting sends are cancelled, unused approvals end, the permission to talk outside ends, kureha stands stopped;
- besides: cards that wait for a press (requests, look-ups, decisions, answers to makiba) end, and messages of the other
  channel are left out of every later edit. Reminders that wait come once more, as after a put-back. An outside job under
  way goes on, and its page comes in the new chat;
- **only a `再開` sent after the change opens the gate.** In Slack the mark `heard` is set to this moment. In Discord
  the chat part drops every message from before it but a stop: a Discord id holds the time it was made.

**Messages with open buttons in the old chat** stay as they look. kureha is not connected there, so a press does
nothing. kureha cannot rewrite them, so the words are in the new chat:

> **チャットを Discord から Slack に変えました**
> 安全のため、止めた状態で始めました。
> 送信待ちを2件取り消し、承認を1件無効にしました。送るには、もう一度承認してください。
> Discord に残っているボタンは、もう効きません（Discord に戻したときの「停止」だけは別です）。前のメッセージは Discord に残ります。kureha からは消せません。
> 「再開」と送ると動き始めます。待っている判断は、そのあと一覧でお見せします。

The list after the resume is the morning list's, sent once out of its time.

`kureha forget` cannot reach the cards of the chat that is not in use. Its answer names them:
`前に使っていた Discord にあるカードの文は、kureha からは書き換えられません。気になるものは、Discord で消してください。`

## 6. What changed in `docs/design-concept.md`

An entry of 2027-01-01 in "Decided"; a sentence at the end of the entry of 2026-12-10 on the conversation entry; and a
paragraph after the list of "The five bands", which says how to read the word Discord there. Every other line stays: each
is true of today's Discord.

## 7. The slices

**Worth doing before the second chat is chosen: none that changes the program.** Most slices below only move code
until a second chat uses it, and their shape depends on that chat: Slack needs text as runs, another may not. They would
also cross all the work under way.

One test alone could go earlier, slice 0. It changes nothing in kureha and keeps the list of section 2 from growing. It
can be left out: slice 1 then brings the same test itself, in its final form.

| | Slice | Declared test | Waits for |
| --- | --- | --- | --- |
| 0 | A test lists the files that hold Discord's own words outside the joint (its JSON, limits, library, name in texts). A new file fails it; a file that no longer does must leave the list | `tests/chat_words.rs`. Tests only, so nothing fails first | 525, 527, 529, kureha#415 |
| T | **Trial** in a real Slack workspace of the person's, with a throw-away script, not in this repository | None; its answers go into `docs/other-chat.md` | The person's choice of Slack |
| 1 | The plain type for a message, drawn by the chat's part, byte for byte as today; the trait is called `Chat` | `tests/chat_words.rs`: layouts, `life.rs` and the limits hold nothing of Discord's. It fails first, since they hold its JSON | T, 525, 527, 529, kureha#415, kureha#322 |
| 2 | `KUREHA_CHAT` with the one value `discord`; the chat's name in texts, `kureha doctor` and errors comes from it | `tests/chat_setting.rs`: unset is Discord; an unknown word ends the start with its reason | 1 |
| 3 | The guards as one set of tests that runs on a chat's raw events and its outgoing calls. Discord runs it | `tests/chat_guards.rs`, below. It fails first because raw events cannot be handed in from outside today | 1 |
| 4 | The record: `chat_channel`, `chat_taken`, `chat_button`, the highest id by channel, and the change of chat of section 5 | `tests/chat_change.rs`, below | 2 |
| 5 | The key files of a chat not in use are kept from the model child | `tests/chat_keys.rs`: on Linux and on macOS a model child reads none, there at the start or made later; with one chat's keys alone kureha starts | 2, kureha#415 |
| 6 | "Has all been heard?" asked wherever the gate is, and the read after a gap, as far as it is not Slack's. **Its part of section 3 is not settled: its own design is reviewed first** | `tests/chat_gap.rs`, below, on a stand-in of the trait | 4 |
| 7 | Slack: talk, notices, "stop", threads, and of the reminders what needs no press: one asked with a clear time is taken and told. The rest of them comes with slice 8 | `tests/slack_talk.rs`, on a stand-in for Slack; the gap again, with its history | 3, 5, 6 |
| 8 | Slack: buttons and the form with two fields; no PIN, and doctor and `kureha pin set` say so | `tests/chat_guards.rs` runs on Slack too, by a case for it in `tests/common/`; `tests/slack_no_pin.rs`; `tests/slack_presses.rs`: presses and a form out of order, a press too old, a draft that Slack would fold | 7 |
| 9 | `README.md`: setting Slack up, what leaves the machine for each chat, what is weaker | None: documents | 8 |

`tests/chat_guards.rs` holds, for each chat:

- the filter: a stranger, another channel;
- presses: a repeated one, one of an older life, an old stop button that still stops;
- approvals: a button only when recipient, subject and body stand whole in both forms of the message; none when one is cut
  or holds a hidden character; the plain form after a refused layout; a press after the draft changed approves nothing;
- the PIN, where the chat takes one: it is printed nowhere;
- "stop" while the chat answers nothing else.

`tests/chat_change.rs` holds: a record of today keeps every row; an old record first started with another chat stands
stopped, a new one does not; another team, and another person in Discord, is a change; an old record first started with
another person in Discord goes on and holds that person from then on (the change that is not seen); and after a change, in both
directions: no old button but stop, no send and no approval counts, one DM says so, a `再開` sent before it opens nothing,
a new message that was edited has buttons that work, a reminder pressed before takes a press, and an approval and its
track record say by which kind of button they came.

`tests/chat_gap.rs` holds: a send that falls due in a gap waits, and is cancelled by a stop found there, also when the stop's
write is slow or fails at first, and after a kill between a live stop and its write; a stop older than a message that
arrived live is still found; `再開` then `停止`, and `停止` then `再開`, both end stopped, in the gap and while it is being
read; a `再開` of the gap that is delivered only after the read has finished opens nothing, and a stop so delivered stops;
a yes pressed before a break and delivered after it, within the 60 seconds, approves nothing; a form opened before a break
and sent during or after it changes nothing; a press and a form that arrive during the read are refused at once;
an edited message, and a history that is not whole, stop; `外に聞かない` in a gap ends the permission; no other message of
the gap is carried out.

Until slice 8 has landed, `KUREHA_CHAT=slack` ends the start with `Slack はまだ使えません。`, so no half a guard is ever in use.

**The trust list.** Slack's part is `src/gate/slack.rs`. `src/gate/` is on the trust list as a folder, so the file may
reach the network from its first commit, and no change of `.github/` has to land first. `tests/sender.rs` names the
files that may, and is on the list: slice 7 asks the person for that edit. The new tests of guards go on the list
afterwards, by the person's own hand, as those of other slices did (#521).

CI runs `cargo test --locked` in two jobs, on Ubuntu and on macOS (`.github/workflows/ci.yml`), at each commit it is
given; the comparison of the test commit with the head is makiba's, not the workflow's. Each test above fails first on
both systems; `tests/chat_keys.rs` tries each system's own isolation. Slices 3, 7 and 8 need a local port for the stand-in
of the chat, as `tests/answer_pin_discord.rs` does today; a worker on macOS cannot run those cases and takes them from CI.

**What the trial must answer.** Does a repeat carry the same `action_ts`, and when does one come? What does the person see
when a press gets no answer? Does an edit draw a link's preview? How does a thread's message show itself, and an edited one
in the history? How does Slack say that a history is not whole? What came during a gap, and does a history read give it?
Does Slack tell kureha how many connections are open, so that a stranger's shows? What can an owner export, read on the
help pages by the person in a browser?

**Against the work under way** on 2027-01-01. The lists of files that the three pull requests change were read, not
every line:

| Work | Touches | What it means |
| --- | --- | --- |
| The three open pull requests (525, 527, 529) | `store.rs`, `text.rs`, `said.rs`, `mod.rs`, `forget.rs`, `decision_answer.rs`; 525 also `layout_morning.rs`, `notify.rs`, `morning.rs`, `doctor.rs` and `main.rs` | No slice before all three have landed: 0, 1, 2 and 4 change the same files. What they add to the texts and layouts joins the list of section 2, which is made anew then |
| kureha#415 | Moves `answer.rs`, `makiba_keys.rs` and `screen.rs` to `src/makiba/` | Slices 0, 1 and 5 after it: the list names files by path, and slice 5 uses the rule of `makiba_keys.rs`. The PIN's form then lies in `src/makiba/`; "can you take a PIN?" is asked there |
| kureha#322 | A cancel button on the card of an outside job | Slice 1 after it, since both change `look_up.rs`. That button joins the guards of slice 3. After a change of chat the old button is dead while the job goes on, so the list after the resume has to show a running job with a cancel button |

**Why they are cut this way.** A setting a user sees (2), a record that changes (4) and a second chat (7, 8) could each
land alone. The guards' tests (3), the keys (5) and the gap (6) have owners of their own, the isolation and the send gate,
and fail for other causes than the drawing (1). Slack waits for a trial and for the person's choice. Slices 7 and 8 are
apart because "stop" and talk can be shown without any approval.

kureha#364's definition of done, by slice:

| Item | Slice |
| --- | --- |
| Discord's particulars only in its part, held by a test | 1 and 2 |
| A second chat by writing one part | 7, 8 |
| Approvals, stop, PIN and record as strong; same tests for each; what a chat cannot give is not offered, doctor says so | 3, 4, 5, 6, 8 |
| Only the person's own DM | 3, 7 |
| An installation of today goes on | 2, 4, 5 |
| "What leaves your machine" for each chat | 9 |
| The design and its words | This document |

## Pages of Slack that were read

All on `docs.slack.dev` but [S22].

- [S1] /apis/events-api/using-socket-mode
- [S2] /authentication/verifying-requests-from-slack
- [S3] /interactivity/handling-user-interaction
- [S4] /reference/block-kit/blocks/actions-block
- [S5] /reference/block-kit/block-elements/button-element
- [S6] /reference/methods/chat.update
- [S7] /reference/block-kit/blocks
- [S8] /reference/block-kit/blocks/section-block
- [S9] /reference/block-kit/blocks/container-block
- [S10] /legacy/legacy-messaging/legacy-secondary-message-attachments
- [S11] /reference/methods/chat.postMessage
- [S12] /messaging/unfurling-links-in-messages
- [S13] /messaging/formatting-message-text
- [S14] /reference/block-kit/composition-objects/text-object
- [S15] /reference/methods/apps.connections.open
- [S16] /reference/interaction-payloads/block_actions-payload
- [S17] /reference/methods/conversations.open
- [S18] /reference/interaction-payloads/view-interactions-payload
- [S19] /reference/events/message.im
- [S20] /reference/methods/conversations.history
- [S21] /reference/events/message
- [S22] https://slack.com/trust/privacy/privacy-faq (its Japanese text)
- [S23] /admins/audit-logs-api
- [S24] /surfaces/modals
- [S25] /reference/block-kit/block-elements/plain-text-input-element
- [S26] /reference/block-kit/block-elements/number-input-element

Not read: every page of `slack.com/help` that was asked for (exports of a workspace, retention, the Discovery API,
approval of apps, limits of the free plan, members' accounts), refused with 429; and who can work on an app's settings
(the page asked for is not there, 404).
