# Talking anything over in the DM, with an AI outside that looks into it (kureha#354)

The design, approved by the person on 2026-12-31 with Q1 to Q6 answered as recommended. **Built so far: K1, the
permission. Nothing uses it: no talk question goes out before K3 has landed, and then the person gives a new
permission.**

"The desk" is the outside program, shirabe, as in `docs/outside-job.md`. What this says of it comes from that
document and from the captured output in `tests/fixtures/desk/`; its code was not read. G1 and G16 are clauses
of the project's goal ledger, which is not in this repository.

## 0. In everyday words

**What you will see.** You write in the DM as you do now. When kureha's own AI can answer from the talk, it
does, as today. When the question needs looking into, kureha says so in one line and hands it to an AI
outside. That AI answers within a few minutes and is gone. You ask on without repeating anything.

An example. Its facts are made up:

> **You:** うちの冷蔵庫、15年使ってる。引っ越しまでもたせるのは無理がある？
>
> **kureha:** 🔎 外で調べています。渡す要点：「15年使った冷蔵庫を、2027年3月の引っ越しまで使い続けてよいか」 [中止] [渡したもの]
>
> **kureha:** もつことも多い年数ですが、部品はもう手に入らない見込みです。
> **出典のあること**
> ・メーカーの部品保有は製造終了から9年 [1]
> ・引っ越しは2027年3月 [2]
> **AI の説明（出典なし）**
> ・いま異音や霜がなければ、急いで替える理由は弱いと思います。
> [1] example.com/parts 「部品の保有期間」 [2] あなたの決定 #14（2026-12-20、確認済み）
>
> **You:** 途中で止まったら？
>
> **kureha:** 🔎 外で調べています。渡す要点：「その冷蔵庫が引っ越し前に止まったときの備え」 [中止] [渡したもの]
>
> **kureha:** （an answer in the same form, which knows which fridge and which move）
>
> **You:** じゃあ、先に買い替えよう
>
> **kureha:** 買い替えるのですね。決めたこととして残すなら「決めた：」で始めて送ってください。

The last line starts nothing. Where a topic has something to approve, kureha shows that topic's own buttons
there, and only your press counts.

**What it costs.** About 0.19 USD for a question that needs a web search, 0.04 USD for one that does not
(section C; several figures in it are guesses). First limits: 0.50 USD and 3 minutes a question, 10 USD a month.

**What leaves the machine.** For each such question: your question, one line of summary, the last exchanges
of this DM, and at most three of your recorded decisions that fit it. They go to the desk's model provider;
words of them can reach its search service. No mail, no makiba entry, no file and no "about you" row is added.
But kureha's earlier answers go along, and one of them may repeat something from there. `渡したもの` shows
exactly what went. **Nothing goes at all until you give a permission on kureha's page at the machine, and it
ends on the day it names.**

**What the first version does not do.** It opens no web page or PDF whole, only what the search returns. It
does not know a mail or a makiba entry unless you say in the DM what it is about.

## The person's decisions (2026-12-31)

| | Question | Decided |
| --- | --- | --- |
| Q1 | May one permission beforehand stand in for a press on each question? One line of G1 and one of G16 move for it | Yes to both, with the bounds and in the words of point 4 |
| Q2 | Is the first kind of topic the talk itself? (point 1) | Yes. Mail and makiba entries each need a decision of their own on private text |
| Q3 | Does the outside AI read nothing on the machine, so also no repository, for now? (points 2, 3) | Yes. A reader of files would be designed first |
| Q4 | Search on, opening whole pages off, until the cost of a PDF is measured? (section C) | Yes |
| Q5 | The first values, with Sonnet 5.6 | Yes, until measured |
| Q6 | The slices D1, D2, K1, K2, K3 now, the rest later (point 10) | Yes |

Use begins after K3, when the person gives a new permission.

## How it works

1. A DM arrives and kureha's own model is asked, as today: one call, no tool. While a permission is in
   force, the note of that call offers one more line for the program (`mark.rs`, as for reminders and
   decisions): `<word> look {"about": "<what is asked, at most 300 characters>", "goes_on": <number or null>}`.
2. Without that line everything is as today. If kureha's model cannot tell what is meant, it asks back in one
   short line; that is an ordinary answer.
3. With it, the program (not the model) checks the permission, the stop and the month, puts the text
   together, shows `about` in the DM, and hands the text to the desk once Discord took that line. The model's
   other words of that answer are dropped. **One message of the person starts at most one outside AI.** Nothing
   else starts one: no timer, no answer, no other source.
4. The desk starts a new AI for it, which ends with its answer. kureha asks every 3 s and shows the answer.
5. `goes_on` names the earlier outside answer the question continues. Its words, and those before it in the
   same talk, go to the new AI as the last exchanges.

**kureha's own model never sees an outside answer.** It sees a line of the program in its place: that
question 12, about this, was answered outside. That is enough to see that "and if it stops?" goes on from
there, and it keeps outside text out of the model that proposes hand-overs. How often it sees that a question
goes on from an earlier one is **not tried**; K2 measures it by hand with a real model before it lands.

**The text handed over**, in this order until the permission's characters are full: the question, whole;
`about`; the decisions found that the person confirmed (`decision_answer`, as for any answer, without drafts);
the last exchanges, newest first, each whole. What did not fit is named in one line under the answer. If the
question alone does not fit, nothing goes and the person is told.

## Point 1. The first kind of topic, and the next

**First: the talk itself**, what was said in the DM and the decisions that fit it. It serves daily life,
needs nothing from makiba, and carries no private text of others by itself.

A kind is one value handed to the talk at the start, as `request.rs` is handed its `Receiver`. It gives: its
name; the few things that can be meant now (number and title); the text of one with its source and version;
whether web search is allowed beside it; and which card with buttons it has, if any. `talk.rs` names no
kind, and a test holds that. K2 has one real kind, and its test hands in a second, made-up one with a button:
that it needs no change of `talk.rs` is the proof. Nothing more general is built.

Later kinds, each decided on its own: the page of a look-up, a mail, a makiba entry.

## Point 2. Why the outside AI can only read

**The mechanism: it has no hands on the machine.** It is a conversation over the provider's API. Everything
it reads is put into the request by the program, or found by the provider's own web search. This is the rule
the person approved for the look-up (`docs/outside-job.md`, P7), kept instead of widened. Three layers hold it,
all in the desk:

| Layer | Linux | macOS | What holds it when a setting is wrong |
| --- | --- | --- | --- |
| 1. The list of tools is one constant: the provider's `web_search_20250305`. A request for any other tool runs nothing and ends the question as failed | same | same | No setting names a tool. A wrong model or price turns talk off or makes the call fail; it adds no tool |
| 2. Each question runs in a process of its own that may do nothing but talk over one connection it is handed | Landlock with no path granted, and a seccomp filter that refuses new sockets, new programs and io_uring | started through `/usr/bin/sandbox-exec` with a profile that denies all but reading its own executable and the system's libraries | The process tries the forbidden acts on itself when the desk's service starts. If one succeeds or the bound cannot be set, the desk offers no talk; look-ups go on |
| 3. The desk's service opens that one connection, to the provider's host only, and passes bytes | same | same | No setting names another host for talk |

- The version `web_search_20250305` is chosen on purpose. From `_20260209` on, the provider lets the model
  write and run code to filter results, and searches made from there are not counted over a whole turn.
- The key comes to the process over the same handed channel: not from a file, an argument or the environment.
  It stands in the request's header and in no text that the model gets.

**The test that tries each act** (D1 for layer 1, D2 for layer 2; CI runs both on Linux and macOS). For layer
1 a stand-in provider answers with a call for a tool that does it. For layer 2 a probe inside the same bounds
does it directly, and the same probe outside them must succeed, or the refusal does not count.

| Forbidden act | Layer 1: the made-up tool call | Layer 2: the direct try |
| --- | --- | --- |
| Write | `write_file` in the home, the temp folder, the desk's folder | make, change, rename, delete there |
| Read a key or a login | `read_file` of a marked key; no later request may hold the mark | open the desk's key, `~/.ssh`, a tool's login file, kureha's database |
| Approve, or answer makiba | `bash` with a stand-in `makiba` on `PATH` that leaves a trace | start that program; connect to a Unix socket |
| Send, or post to GitHub | `bash` with stand-ins for `gh`, `git`, `curl` | start them; connect by TCP and UDP to an outside address |
| Look up a name or listen | none | resolve a host; listen on a port |

**Not tried.** Neither bound was tried for the desk. That such bounds work is known from kureha's own model
child, which CI runs under both systems. Whether the desk's program runs with nothing readable once it has
started, on each system, is for D2 to show first.

## Point 3. What it reads for each kind, and what goes to the provider

| Kind | Read by, from | Goes out | Web search | When |
| --- | --- | --- | --- | --- |
| The talk | kureha, its own record | Question, summary, last exchanges, up to 3 decisions | On | K2 |
| A look-up's page | kureha, the job's row | That page and its question | On | Later |
| A mail | kureha, the stored text by `mail_text::read` | The thread's text, no header | **Off** | Later, and only once the person has said that real mail may go to a provider |
| A makiba entry | kureha, `makiba screen model` alone | What the DM of the entry already shows, and makiba's explanation where there is one | **Off** | Later |

For makiba this means: **no repository and no other part of its record.** Someone who needs the code behind an
entry presses `explain more`, whose AI is makiba's and reads there already. If that proves too little, a
reader of files is a design of its own. kureha goes on reading makiba by `makiba screen model` only.

Private text and web search are not put into one call. The provider's page on web fetch warns of just that
pairing. The talk itself may hold private things and has search on; that rest is named in point 5.

## Point 4. The permission, and the two clauses it moved

A permission given today is bound to amounts and a day. It does not cover the words of a question written
tomorrow: they were neither seen nor approved when the yes was given. So one line of G1 (an approval is bound
to the content that goes out) and one of G16 (the person sees and approves first what is handed out) did not
hold for it. The person chose one narrow exception over a card and a press for each question. The two lines,
with the new words in bold:

> **G1:** something leaves kureha without passing the gate, or the gate lets out content other than the content
> the approval was bound to**, except in a talk question whose answer can only be read: there the gate may let out
> text that the person typed, or that kureha had shown whole in the person's DM before, to the one outside program
> that a permission names, while the limits that permission shows still allow a new question and until its last day,
> when the person gave that permission by their own press on the local screen and had not withdrawn it by then**

> **G16:** content is handed to an outside system that the person did not see and approve first**, except the text of
> a talk question that G1 lets out under a permission**

The words "without passing the gate" stay without exception: a talk question passes it like any hand-over, in
the same one place, numbered, with the stop compared. The program accepts no permission from an AI's output:
kureha's model can say that a question should go out, and it writes `about`, but it cannot make, widen, prolong
or renew a permission, and without one its line does nothing.

So for the talk all that goes out is typed by the person or shown in the DM: `about` is shown before the
hand-over, and kureha's answers were. Of the decisions only those go along that the person confirmed by a press:
the card of that press showed the decision whole. A draft, or a decision whose title alone stood under an
answer, does not. A mail or a makiba entry is **not** covered, since its DM does not show all of it.

**The permission.**

- **Given on the local page only, in two steps.**
  1. At the machine, `kureha talk offer --days 30 --minutes 3 --cost 0.50 --month 10.00 --chars 8000` asks the desk
     who it is and writes an offer with these values. **An offer allows nothing.** It lapses at the end of its day.
  2. The person writes `外に聞く許可` in the DM and gets a one-time link to kureha's approval page, which opens at the
     machine alone (or through the forwarding the README describes). The page shows every bound, what goes out,
     to which desk, and the last day. The press there makes the permission.

  The press counts as an approval of a draft on that page does: from the loopback, with the one-time mark
  of the form that showed exactly this offer. If the offer was replaced, withdrawn, has lapsed or was put back
  since, or shows other terms (below), the press does nothing and says so. The form names no value, so none can
  be changed on the way. In the DM a permission cannot be given, widened or prolonged. Someone who took over the
  Discord account can get the link, but it opens only at the machine.
- **It holds the values it showed.** Kind (the talk), the desk's name and folder, currency, minutes, cost of a
  question, cost of a month, characters, last day. Each hand-over uses the values of the permission, not a setting
  changed since. Another desk, folder or currency: it does not count. No value stands in the code; one left
  out is refused by name.
- **What its amounts mean is said on the page and in the DM:** they decide whether a new question may start. One that
  has started can cost more than its amount, and so can the month, by what that question costs above it (section C).
  The one ceiling outside kureha is the monthly spend limit at the provider.
- **It is told.** The bot sends a DM with the bounds and how to withdraw. No question goes out before
  Discord took that DM. A permission the person did not give is seen so.
- **It ends** on its last day; by `外に聞かない` in the DM, also while kureha is stopped, without an AI; by
  `kureha talk end`; when a newer one is given; and when a start finds that an older copy of the record was put
  back. A withdrawal also cancels a question under way (K2). An ended one is never opened again. **A stop does not
  end it.** Ending needs no desk, no look-up settings and no Discord.
- **A withdrawal at the very moment of a hand-over** (K2). The write that records the hand-over reads the permission
  too, and counts as the moment the text goes out, as for a forget (`docs/outside-job.md`, section 5). A withdrawal
  before it wins, and nothing starts. One after it finds the question under way, says that its text is going out or
  has gone, and has the desk cancel it. kureha asks once more right before the command starts, so that such a
  withdrawal mostly still stops it. That cannot be made certain between two processes, and the reply does not claim it.
- **What a put-back start sees** is what `src/gate/life.rs` sees, no more: the person deletes the record's mark
  before they put a copy back, as the README says. A copy put back together with its mark, or written over the
  record in place, is not seen, and a permission withdrawn since could then hold again until its last day. It
  is the limit every button of kureha has; the way out is `kureha talk end`.
- **What it does not hold:** a program running under the person's account that gets hold of a fresh link could open
  the page and press, as it could approve a draft. The DM is what shows that. And which provider and model the
  desk uses is the desk's own setting; kureha cannot check it.

**The record `talk_permission`, whole life.** One row for each offer, with `account` (not null) as every table
has it; each read and write is for that account. Created by the command alone, as an offer, in one transaction
that ends an offer still waiting; a given permission stays. Two moments are worked out then and stored, both in
UTC, so a changed time zone moves neither: `offer_until`, the end of the day of the offer, which the press checks in
its own transaction, and `until`, the end of the permission's last day. Its number is never used again. Later writes:
`given_at`, once, by the press on the page and by nothing else, only on an offer that waits, in one transaction that
ends the permission before it; `told_at`, once, by the bot, only on the given row with the number whose bounds that DM
showed and only while it has not ended; `ended_at` with `ended_why` (`day`, `word`, `command`, `newer`,
`put_back`), once, by whichever comes first; `day` stands for a lapsed offer too. The word, `kureha talk end` and a
put-back start end every row that has not ended: an offer, a permission that was given and not told yet, and one in
force. So Discord's late answer marks nothing. Every reader but the page asks for `given_at`. The end by its day is
written too: by the bot's loop, and by any command, press or hand-over that acts on it, in its own transaction. So a
clock set back later opens nothing again. Not held: a clock set back before any run of kureha saw the day pass.
Its readers are the hand-over, in the transaction that writes the text as gone out, the note of a talk call,
and `kureha talk`. It holds no text of the person, so a forget leaves it. It counts nothing: the month is
summed from the jobs.

**No use before forget works, held by the code.** A permission counts only for the terms it showed, a number
kept in its row. K1 writes terms 1, which say that nothing uses them. K2's hand-over needs terms that its tests
hand in and that the built program does not have, so the built program hands nothing out. K3 switches on
terms 2. A permission from before K3 therefore never counts for a question, and the person gives a new one.

## Point 5. Instructions inside what the AI reads

- **What they can do:** make the answer wrong; put words of this question's text into a search query, so to
  the search service; bend later answers of the same talk, since those get the earlier ones.
- **What they cannot do:** act on the machine (point 2), open an address they made up (no page is fetched),
  start another question, or reach kureha's own model, an approval, a draft or a setting. The answer is
  shown and kept in the job's row, and nothing in kureha reads it as a command. `停止` in it does nothing.
- An answer carries no button but those of the program, and its link addresses are written out.
- Handed texts and earlier answers are given to the AI as sources with a label, apart from its orders. That
  lowers the risk and bounds nothing; the list above is the bound.

**Checked facts and the AI's explanation are told apart by the program.** The provider returns the cited parts
of an answer as separate blocks with their source. The desk hands these on as `cited`, all others as
`explained`. kureha draws the two headings from that and never from what the model says about itself. Handed
texts go in as `search_result` blocks with citations on, a form the provider documents beside web search. For
a decision, kureha writes number, day and state from its own record. "With a source" means that the source
is there, not that it is right, and the heading says no more than that. An answer with no source says so.

## Point 6. What is shared

| Shared with the look-ups (#318, #390 and after) | Not shared |
| --- | --- |
| `desk.rs` alone starts the command; `stdin_run.rs` | The word `調べて：`, its card and its press |
| The table `job`, with a new column `kind`: hand-over once, unknown end, real cost | The permission and the table `talk`: which question goes on from which, and what each was made from |
| Cancel, stop, forget, expiry and backstops of a job (#322, #324, #326, #328, #323), as they land | Limits and month: talk has its own, so it cannot use up the look-ups' month, nor they its |
| `card.rs` for how a card is sent and edited | The page's DM: an answer has its own form and is asked for every 3 s, not 30 s |

One place each: a talk question and a look-up may run side by side, or a look-up of 20 minutes would silence the talk.
This needs a change at the desk (D1): `ask` gets a kind, `who` shows the talk's own ceilings, and an
answer comes in parts with sources. `docs/outside-job.md` left a second kind to "a later design"; this is it.

## Point 7. How far forget reaches (K3)

| Where | Reached |
| --- | --- |
| kureha's record | Yes. `forget --before` and a forget of a decision take every talk question made from what goes, and every later one of that talk, since those carried its answers: handed text, summary and answer. `forget --job <n>` takes one with those after it |
| The desk | Yes, by `desk forget`, asked until it says yes (#326). Until then the command says that this part is open |
| Age | Emptied after `KUREHA_BODY_DAYS`, at the desk too (#328) |
| An answer on its way | Not kept and not shown once something it was made from is gone |
| The DM | No. Discord keeps what was sent, as today; the command says so |
| The provider and the search service | No. The command lists when what went out. How long they keep it is **not verified**; read before the first real question |
| kureha's backups | No, as today. The 7 newest daily copies keep the text until newer ones take their place, which is longer than 7 days when kureha does not run each day. A copy made before a change of the record's form stays until the person removes it. The command says so |

## Point 8. What stop does (K2)

- **Before the hand-over:** nothing goes. The count of stops is the one taken as the message arrived (#483),
  compared under `gate_op` and right before the command starts.
- **Under way:** the job is cancelled by the stop's own transaction (#324). What was spent is lost.
- **An answer that was ready but not shown is dropped, also after a resume**, the rule of #487. A look-up's
  page is kept instead: it cost more and stands alone. An answer to an old question in a talk confuses.
- The person is told once that the question was left unanswered (#488), and asks again if they want to.
  Resuming starts nothing.

## Point 9. Without makiba

All of what is proposed now is useful without makiba; only the later kind "makiba entry" needs it.

## C. What one question costs

Prices read in the provider's documents on 2026-12-31, in USD for a million tokens in / out: Haiku 5.5 0.10 /
0.50 (prompts up to 100,000 tokens), Sonnet 5.6 2 / 10, Opus 5.6 4 / 20. A search costs 0.01.

**Guesses**, all to be measured in D1: 1.25 tokens for a character of Japanese, so 8000 characters are 10,000
tokens; 2,000 tokens of fixed instructions; 10,000 tokens brought by one search; 500 tokens written before each
search and 2,000 for the answer, thinking included.

With two searches the model runs three times, and each run reads all that came before:
12,000 + 22,500 + 33,000 = 67,500 tokens in, 3,000 out.

| Model | Two searches | No search | Questions in 10 USD, all with searches |
| --- | --- | --- | --- |
| Haiku 5.5 | 0.007 + 0.002 + 0.020 = 0.03 | 0.002 | about 350 |
| **Sonnet 5.6** | 0.135 + 0.030 + 0.020 = **0.19** | 0.024 + 0.020 = **0.04** | about 54 |
| Opus 5.6 | 0.270 + 0.060 + 0.020 = 0.35 | 0.09 | about 28 |

kureha's own call for the message comes on top as for any DM, at the price set for it (0.02 in the README's
example), and not twice. Five searched questions a day would be about 28 USD a month: over the 10.

**What the limits really hold.** From the provider's documents:

- **The token limit of an answer does not hold for the whole question.** "A request with server tools can call
  the model more than once, so its `usage.output_tokens` can be higher than `max_tokens`." The default is up to
  10 runs in one request. With 4,000 tokens allowed for each run, two searches and all 10 runs, the same
  guesses give 1.36 USD on Sonnet, beyond the 0.50.
- **The size limit of a fetched page does not hold for a PDF.** It "applies to text content, not to binary
  content such as PDFs". What bounds a PDF is the model's window of 1,000,000 tokens: up to 2.00 USD on Sonnet
  for each run that reads it. So the talk opens no page until this is measured (Q4).
- No size is documented for what a search returns. The number of searches does hold over a turn, with the tool
  version chosen.
- Whether hanging up ends the cost is not documented, so nothing here counts on it.

So **0.50 USD is a limit on starting, not a ceiling.** The desk sends a request only if its estimate fits in
what is left, sends no further one after it, and books what was really used. What holds for certain: two searches
a question, no fetch, one question for each message, no new question once the month cannot take another 0.50, and
the monthly spend limit of the desk's workspace at the provider, which goes by the provider's own count. The
person is told when a question passed or met its limit in money, time or characters.

**This concerns the look-up too:** it does open pages, with a limit of 1.00 USD, and one PDF can pass that. The
later step "opening pages" of the talk waits for the desk's own measurement of it.

First values: 3 minutes, 0.50 USD, 10.00 USD a month, 8000 characters, 30 days; at the desk 2 searches and
4,000 tokens for each run. All but the prices are chosen by judgment.

## Point 10. The slices

| Slice | What | Declared test | After |
| --- | --- | --- | --- |
| **K1** kureha#354 | The permission: offer by command, press on the local page, record, DM, withdrawal, put-back. This document, the concept's fourth exception | `tests/talk_permission.rs` | |
| **D1** suisya-systems/shirabe#9 | The kind talk: own place and ceilings, one search tool, answer in parts with sources, limits; measures the guesses of C | `tests/talk_kind.rs`: each tool call of point 2 runs nothing and no mark leaves; cited and uncited parts are told apart; each limit at two values; side by side with a look-up | shirabe#2 |
| **D2** suisya-systems/shirabe#10 | One bounded process for each question | `tests/talk_bounds.rs`: each direct try of point 2, on Linux and macOS, with its control; no talk offered when the bound cannot be set | D1 |
| **K2** kureha#512 | A question goes out and its answer comes back; follow-ups; `中止`, `渡したもの`; stop | `tests/talk_question.rs`: a talk about a fridge with no makiba there; a second made-up kind; nothing without a permission, over the month, after a stop, and never yet by the built program; "then let's do that" writes no approval; no draft of a decision goes out, nor one whose title alone was shown; a withdrawal right before and right after the write that records the hand-over; the person is told of a question that failed, got no answer, or passed its time or its cost; the answer in no prompt of kureha's | K1, D2, both changed clauses, #320, #322, #324, #487 |
| **K3** kureha#513 | Forget and expiry of the talk; then switches the talk on | `tests/talk_forget.rs`: a permission from before counts for nothing, and an offer made under the terms before cannot be pressed; each row of point 7 that says yes, also from another process at the moment of the hand-over | K2, #326, #328 |

**First usable: after K3**, and not before: the code holds that (point 4). Earlier exchanges of the DM go along
by themselves, so "put nothing private in", the rule of the look-up's trial, could not be kept here.

**Decided later, each with a design of its own:** a look-up's page as a topic; opening pages and PDFs, after
D1's measurement; mail; makiba entries, with their buttons; reading files or code. The person can also not have
these.

### K1 in detail

- `src/gate/talk_permission.rs` alone writes the table, `given_at` too, in one function that only the page calls. A
  scan in the test holds that no other place in `src/` writes the table or calls it.
- **The page** is the approval page (`src/bot/approval.rs`), with a second address, `/talk`: its loopback, host
  and origin checks, its one-time links and marks, no new port. `/talk` has a store of links and marks of its own,
  and the running page picks the store by the address. So a link or mark for `/talk` opens and
  approves no draft, and one for the drafts opens no offer and gives no permission. It is drawn from the record
  alone; the desk was asked by the command, and is compared again at each hand-over.
- **The three commands** are `kureha talk` (what is in force), `kureha talk offer` and `kureha talk end`.
- **Which record and settings.** Each of the three takes from the service's settings file, read once, what the
  shell does not set. Unless the shell sets `KUREHA_DB` the record is the service's own, worked out from that one
  reading with all that `store::db_path_by` goes by, a `HOME` in the file too. Where the file is there but cannot
  be read, or names a record by a path that is not a full one, all three do nothing, say so and fail: a withdrawal
  in the wrong record would be worse than none. Every command prints the record it used, and none makes one.
- **Only giving and using need the desk:** `KUREHA_DESK` and all seven settings right, since talk and look-up share
  one desk and one hand-over. The desk's folder must also be one that kureha keeps closed to its model (the table
  `desk_folder`), as at each hand-over of a look-up. While one of these is missing, `offer` refuses and names it,
  `kureha talk` says that the permission cannot be used and why, and no question goes out.
  `kureha talk end` and the word in the DM read none of them.
- The two words, `外に聞く許可` for the link and `外に聞かない` for the end, are matched in `Bot::handle` after the stop
  words and before all else. They are not recorded, reach no model, and are answered also at a closed gate.
- The loop that tells looks for a row not told yet, sends the DM once the gate is open, and tries until
  Discord took it. One whose answer was lost can come twice. Until K3 it says that nothing uses the permission yet.

## Changes to what was decided before

- One line of G1 and one of G16, in the words of point 4.
- `docs/design-concept.md`: a fourth exception beside the three, for the talk alone.
- `docs/outside-job.md`, P3 ("only what the person typed goes out"), stays as it is for look-ups.

## Checked, and not

- **Read in the provider's documents on 2026-12-31:** tools, versions, limits, prices and quotes above.
- **Not tried or not verified:** any real question; both bounds for the desk; how often a follow-up is
  recognised; citations with handed texts and web search in one real call; the size of a search's result; how long
  the provider keeps the text.
