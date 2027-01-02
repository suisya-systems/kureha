# Design concept: the proactive partner (2026-12-10)

This document is the target kureha is meant to reach. It is NOT a description of what is built:
read the code and README.md for that. A proposal beyond what is built is checked against this
document first.

## Phases

The concept itself named phases in two places only: the delegation ladder (below), where every kind
of send starts at "show only" and moves up by track record, and a first week that is useful without
sending anything (see "What was added for living with it for a year"). The person decided the
phases below on 2026-12-23 (kureha#227). A phase says when a part comes, not that it is built.

1. **makiba**: watching its pending entries, the DMs, putting an entry off, the morning list,
   "stop".
2. **One real mailbox, "show only"**: mail read from a folder on disk, awaited replies, "needs
   reply" matters, drafts, approvals, the gate with a sender that only records, methods, "about
   you", the weekly numbers. The first week of use is in this phase. After that week: a calendar
   read from a file, with the free slots handed to the executor and checked by the gate.
3. **A real sender**: the key store in the gate, and every send approved by the person. Before it,
   the gate check for a reply that quotes a mail the original party did not write (kureha#215).
4. **Delegation**: sending by the step a kind has earned, absence rows, the disclosure line. First
   the fallback to "show only" of a kind with a check that is not in use (kureha#208), then the
   sends (kureha#187) and the person's own absence (kureha#189).

Beside phase 2, and before phases 3 and 4, since it needs neither: **the first job handed outside**
and its way back (kureha#311, `docs/outside-job.md`; see "Decided", 2026-12-25).

In no phase yet: documents as a source, a second account, full-text search for the front agent, the
narrow port as MCP tools, irreversible acts, seed writing samples and seed "about you", the audit
of methods, the reconnect button, undo and "forget" on the screen.

## Headline

The program holds the record and the keys; the AI only hands out drafts through a narrow port.

It is the same build as makiba, used for work outside development, where kureha is the go-between:
work that takes long or needs outside tools is done outside it and comes back through it (see
"Decided", 2026-12-25). Watchers, clock, gate and record are ordinary program; the AI never touches
the database or the keys. What is sent, its kind, and whether an approval is still valid are decided
by the gate from the content, never from fields the AI wrote.

## The five bands

- **Outside world**: mail, calendar and documents; Discord; makiba (dev work, an outside system);
  the outside system that looks into a question (kureha#311); the people mail goes to.
- **Program** (resident):
  - watcher and connectors: no AI, read-only; each connector writes a "last read at" time.
  - Discord bot: the person's DM only, approval buttons, "stop".
  - clock: wakes "not yet" rows at their review time.
  - gate: the only place keys live. See "The gate".
- **Record** (one SQLite database): observations (source id and version), promises (review time),
  conversation (also non-task talk), "about you" (the person can correct it), notices (daily cap),
  drafts, approvals (bound to content), track record per kind, sends (numbered), event log. Every
  row carries the account it belongs to.
- **AI**: a front agent (talks, judges, voices notices) and executors (one per matter, no outside
  network). It holds no key and no database. The program chooses the rows and the volume it
  reads. The model is swappable.
- **Person**: approves only through Discord buttons (revocable kinds) or the local screen
  (irreversible acts), with the four exceptions named below.

Where this document says Discord, a Discord button or the Discord bot, it means the chat in use and kureha's part
for it (kureha#364). Today that is Discord alone.

### What crosses between the bands

- Outside world to program: connectors read; nothing is written outside by a connector.
- Program to record: the program writes observations, events, sends, track record and the
  "last read at" times. Approvals and the track record are written only from the person's
  operation; the AI can write neither.
- Record to AI: only the rows the program chooses, over the narrow port. The front agent also gets
  read-only full-text search over conversation and "about you".
- AI to record: only what the narrow port allows (next section). The AI cannot write approvals or
  the track record, and an "about you" row it proposes becomes real only on the person's
  confirmation on the screen.
- Record to outside world: only through the gate, as numbered sends; a text handed to the outside
  system of kureha#311, or as a request for new work to makiba (kureha#353), too, with a number and no
  undo window (second and third exception, below).
- Outside system to person: the page and the question that come back are text from outside. They are
  shown to the person and go into no prompt of kureha's. A talk's own earlier answers are to go back to
  the outside system with the next question (kureha#354; not built yet).
- Person to program: Discord buttons and the local screen. "Stop" needs no AI.

## What the AI writes, and what only the person's act writes

The AI may write only: drafts, matters, "not yet" rows, conversation replies, notices, and "about
you" proposals.

Only the person's own act writes an approval: a Discord button for a revocable kind, or the local
screen for an irreversible act. An approval is bound to the content it was given for.

Four exceptions, accepted by the person. The first (kureha#9): a yes or no to a makiba entry is a
Discord button though it cannot be taken back once makiba has passed it on. It is bound to the
version shown, is off until the person turns it on at the machine, and is never offered on a merge.
On one of makiba's own stops that lets something out or gives an agent more it is offered only for
the stops named in the code, and only with a PIN that the person set at the machine (kureha#277).

The second (kureha#311, 2026-12-25; not built yet): a press in the DM, and a form sent there, hand a
text to the outside system that looks into a question, for good and with no undo window. Its bounds:
the text is typed by the person and seen whole, and it goes to this one system and to no other person.
The approval is bound to the bytes and to the limits of time and money its card showed. Those of money
are estimates: what a job really costs can pass its limit.

The third (kureha#353, 2026-12-26; the way to makiba kureha#378, off until the person sets at the
machine how many a day): one press in the DM hands a request for new work to makiba, for good, with no undo window and no PIN. Its
bounds: the text is seen whole and handed over byte for byte, to this one receiver; a card takes one
press, ever; a stop ends every card that waits. When it is not known whether the text arrived, a further press
hands the same bytes over under the same key to the same receiver, which takes one key once, and counts toward the
day's number (kureha#381). A request is never an approval, nor an answer to one of
makiba's questions. An AI may decide that the card is shown (kureha#377), never what it says: the text is the
person's own message.

The fourth (kureha#354, 2026-12-31; the permission is built, nothing uses it yet), for a talk question
alone, whose answer can only be read: the approval is given beforehand, by the person's press on the local
screen, and is bound to the outside system, the amounts and the last day it showed, not to the content. What
goes out under it is only text that the person typed or that kureha had shown whole in the DM before, to
that one system. It ends on its last day and by a word in the DM, and no output of an AI gives or widens it.
Its amounts decide whether a new question may start; one that has started can cost more. See `docs/talk.md`.

Approvals and the track record are written only from the person's operation (a Discord button or
the screen). The AI can write neither. An "about you" row becomes real only when the person has
confirmed it on the screen; the AI writes proposals only. A decision of the person's (kureha#355) is
drafted by the AI too, and becomes a confirmed one only by the person's press on a card in the DM that
shows all of it. It approves, starts and sends nothing. When an answer rests on one (kureha#453), the
program writes from its own record which one, from when and whether it was confirmed; the AI only names it.

## The gate

The gate is the only place the keys live. Read keys (watcher) and send keys (gate) are separate.

- The kind of a send is computed from the content to send, never taken from a field the AI wrote.
  It is computed from: which connector and which operation, whether the recipients are only the
  original thread's party, whether there are attachments or links, and the account.
- An approval is bound to the body, the recipients and the source version.
- It refuses new recipients, attachments and links.
- Every send gets a number, and there is an undo window (a cancel window of a few minutes) before
  it goes out. A text handed to the outside system of kureha#311 has the number and no window.
- If the result of a send is unknown, it never resends; it shows the case on the screen.
- It checks that the times in a draft fall in the free slots the program computed.

A limit of the gate: choosing the rows for the executor, running it without outside network, and
refusing new recipients, attachments and links close the channels data could be carried out
through. They do not stop text in a mail from steering what the AI writes.

## The system form

One resident Rust program, one SQLite file, and isolated AI child processes. Inside the program:
the watcher, the clock, the narrow port (MCP), the Discord bot, the localhost screen, the event
log, and the gate with its key store. One executable to install.

- The AI children talk only over MCP; their only network is the model API.
- The resident program rebuilds from the record after a restart (the shape makibad has).
- Only the resident program opens the SQLite file. Observation bodies are kept with an expiry;
  "forget" deletes the source rows. A backup is taken daily and before schema changes.
- The narrow port is MCP tools; the program chooses the rows.
- The screen is a localhost web page: correct, undo, forget, and approve irreversible acts (from
  the makiba screen idea).
- The Discord bot talks to the person's DM only: approval buttons for revocable kinds, bound to
  content; "stop" without AI (cancel all pending sends, close the gate, stop the children);
  non-urgent notices batched at set times.

## Program versus AI, per duty

| Duty | Program | AI |
| --- | --- | --- |
| Reading mail, calendar, documents | watcher and connectors | none |
| Choosing which rows and how many the AI reads | program | none |
| Waking a "not yet" row | clock | writes the row |
| Judging, talking, voicing notices | none | front agent |
| Writing a draft | none | executor, one per matter |
| Computing a send's kind | gate | none |
| Checking and keeping an approval | gate | none |
| Keys, sends, numbering, undo window | gate | none |
| Free slots with time zones | program | none |
| Track record, daily caps, money caps | program, from the person's operation for the track record | none (cannot write approvals or the track record) |
| Confirming an "about you" row | the person, on the screen | writes proposals only |
| Eligibility of a method | program counts | writes the summary |
| "Stop" | program | none |

## The delegation ladder

The ladder is set by spot-check track record, per kind.

1. Show only: all kinds start here.
2. Delayed send: for revocable kinds; the undo window is on the screen.
3. Delegated: the person sees results only; every few sends one is pulled back to "show only".

What moves a kind:
- The only condition for a kind to rise is that the samples shown to the person came back with no
  edit.
- Under "show only", the person's edits are normal. They are the evaluation record (the amount
  edited is that kind's track record) and do not demote the kind.
- Under "delegated", an edit on a sample pulled back to "show only" drops the kind one step.
- A model change drops all delegated kinds one step.
- A method change drops the kinds that use that method one step.
- Absence rows make everything "show only".
- Irreversible acts (payment, signature, deletion) are never on the ladder: approval every time,
  on the screen.

## How methods grow from the person's edits

1. Raw learning: edit diffs and results, written by the program.
2. Grouping by kind: the program counts, the AI writes the summary.
3. Eligibility is scored by the program's counts.
4. The person approves in batch on the screen.
5. Methods are versioned rows, selected by kind by the program; the AI never searches for them.
6. An audit removes methods that are unused or do not improve.

Methods are only writing samples and step drafts. The protections live in the gate, not in prose.

## Flow: one mail to a reply

1. The watcher writes an observation.
2. The front agent reads the new observations through the port and writes a "needs reply" matter.
3. The program starts one executor with only that thread and the calendar's free slots.
4. The executor writes a draft row.
5. The gate computes the kind (mail reply, recipients only the original party, no attachment).
   That kind's stage is "show only".
6. The draft arrives by DM. The person approves it as is, or edits it on the screen and then
   approves; the approval is bound to the edited body and recipients.
7. The gate checks that the draft's times fall in the free slots, numbers the send, waits the
   undo window, and sends.
8. The result is recorded. The amount the person edited becomes that kind's track record.

## What was added for living with it for a year

Added after research:
- Stop-all without AI.
- The first week is useful without sending: a morning list of awaited replies and stalled items.
- Seed writing samples and seed "about you". The concept had them in the first week; they are in no
  phase yet (see "Phases"), so the first week starts without them.
- Connection lapses (Google OAuth testing tokens expire in 7 days): write a last-read time per
  connection; send a DM with a reconnect button when it is stale.
- Money caps per day and per month, held by the program.
- Non-urgent notices batched at set times, with a track record for notices too.
- An account column on every row.
- "Forget" deletes the source observations and conversations, keeps a "deleted" row, and records
  which provider got what.
- Absence rows make everything "show only".
- "About you" rows carry confirmation dates.
- Free slots computed by the program with time zones; the gate checks the draft's times.
- An AI-written disclosure line on "delegated" sends.
- Weekly numbers only: approved, edit amount, missed, unused days.

## Decided

- 2026-12-06: Open source; an exit from vendor lock-in.
- 2026-12-06: The goal is "only the work left to humans remains"; AI output is a likely draft, not
  a correct answer.
- 2026-12-06: The box-to-box routing design is inherited from makiba, rebuilt.
- 2026-12-06: The connectors are fixed by AI, run through makiba's triage.
- 2026-12-10: Conversation entry is Discord through a small own bot, the person's DM only;
  revocable approvals by Discord buttons. Not Hermes, not the Claude Code Discord plugin.
  Since 2027-01-01 (kureha#364) Discord is the first chat, not the only one there may be.
- 2026-12-10: "Delegated" sends carry an AI-drafted disclosure; human-edited approved ones do not.
- 2026-12-23 (kureha#227): The phases at the top of this document.
- 2026-12-23 (kureha#227): The first use is makiba and one real mailbox. A program of the person's
  choice copies the mailbox into a folder, fetching only, and kureha reads the folder; in phase 2
  kureha holds no mail credential.
- 2026-12-23 (kureha#227): In phase 2 every kind acts at "show only", whatever step its track record
  has earned, and nothing is sent to a real recipient.
- 2026-12-23 (kureha#227): In the weekly numbers, "missed" is a thread the person answered themself
  that kureha had not named as needing a reply before that answer, and an "unused day" is a day on
  which the person neither pressed a button, nor wrote a DM, nor opened a page.
- 2026-12-25 (kureha#314): kureha is the go-between. The line:
  - Inside kureha: notice, remember, ask the person, take approvals, check before a send.
  - Also inside: the draft of a short mail reply, because one exchange is all the material it needs
    and it is one with the check before the send.
  - Outside: work that takes long or needs outside tools. Development is asked of makiba. Making
    documents is a system apart from kureha.
  - The first job to go outside is chosen in the next entry (kureha#311).
- 2026-12-25 (kureha#311): The first job to go outside, designed in `docs/outside-job.md`:
  - The job: look into a question the person asks in the DM; one page with its sources comes back.
  - It is done by a program in a new public repository, with a model key of its own. Its name is
    decided later. It is built before phases 3 and 4.
  - Only what the person typed goes out. kureha adds no mail, no earlier turn and no "about you".
  - "Stop" ends outside jobs too; what was spent is lost.
  - Every limit and rough figure of a job (its time and money, the money of a month, kureha's own stop
    times) is a setting from outside, never written into the code. A change takes effect with a
    restart. The card shows the job's own time, cost and wait as they are set.
  - A finished job counts in the month with what it really cost, not with its limit.
  - The first values: 20 minutes and 1.00 USD a job, 30 USD a month. They are estimates, which a job
    can pass by part of one request.
- 2026-12-26 (kureha#359): Every notice of kureha: with nothing to say it stays silent; a failure, or
  a source that can no longer be read, is never kept silent.
- 2026-12-27 (kureha#360): Every system kureha is connected to is optional, makiba too. One that is
  not connected is no fault, and nothing is said of it.
- 2026-12-26 (kureha#361): kureha is kept small, and what surrounds it is built outside. Inside:
  notice, remember, ask, take approvals, check before a send, speak up. Outside: fetch, look into,
  make, carry out. So a program outside holds the Google key and puts mail and events down as files,
  which kureha reads (`docs/google-read.md`).
- 2026-12-28 (kureha#361): That program is a small one of ours around Google's command line, in a
  public repository of its own, and a second user account of the machine holds the key. It is built
  only after a trial by the person has shown whether the connection lasts.
- 2026-12-28 (kureha#362): kureha is installed from a prebuilt executable (`docs/release.md`):
  - Four files: macOS on Apple silicon and on Intel (Intel until GitHub's Intel machines end, Fall
    2027), Linux on x86-64 and ARM64, with glibc 2.35 and kernel 6.2 or later.
  - macOS without an Apple account for now: downloaded with `curl`, or with one written line after a
    download with a browser. Signing can be added later.
  - The person pushes the tag that starts a release and presses "Publish release". One job alone may
    write releases, and it runs no build.
  - After an update that changed the form of the record, the way back to the older kureha is open only
    until the new one has been used.
- 2027-01-01 (kureha#364): The chat the person talks in can be another than Discord, designed in
  `docs/other-chat.md`. Nothing is built before the person chooses the second chat; Slack is the candidate.
  - The part that joins a chat stays inside kureha, one file for each chat, and decides nothing: whoever holds the
    connection to the chat could press the person's buttons.
  - One chat at a time, set at the machine; Discord when nothing is set. After a change kureha starts stopped, and no
    button but stop, no waiting send and no unused approval of before counts.
  - Only the person's own direct message is listened to, in every chat. A chat that cannot give a guard does not
    offer the act it belongs to, and `kureha doctor` says so. In Slack that is the PIN.
  - Slack is meant for a workspace that the person alone owns; kureha cannot check that.

## Open

Still to be decided by the person before the first week of phase 2 starts:
- Which mailbox, and which program copies it into the folder.
- When kureha may read real mail; its text then goes to the model provider. Until the person says
  so, only made-up mail is read.
- The amounts of the money caps, and the price of a model call they are counted with.

Later:
- Merge "delayed send" and "delegated" into one step? (One proposal: delegated = send with an undo
  window.) To be decided with kureha#187, in phase 4.
- The unit: "task" or "promise"?
- A separate path for urgent items: add it after "missed" shows up.
- Where the executors run, how the screen authenticates, and the daily observation volume.
- The phase of each part listed as "in no phase yet" (see "Phases").
- Whether the key for a real send is kept inside kureha, in the gate, or outside it. Asked again in
  the design of phase 3, which compares whether a key kept outside opens a way to send past the gate.
