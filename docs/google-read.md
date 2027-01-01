# Gmail and Google Calendar, read only, from what a program outside has put down

Status: the design of kureha#361. NOT a description of what is built. Built are slice A, the person is
told when the program that fetches the mail stopped or fails (section 3, `KUREHA_MAIL_STATUS`), slice F
(section 7), and slice B, today's events in the morning list (sections 2 to 5, `KUREHA_CALENDAR`). The rest
says how the later slices would work:

| Slice | Issue |
| --- | --- |
| A2. `kureha doctor` judges `KUREHA_MAIL_STATUS` | kureha#442 |
| F. The folders that mail and events are put in are kept from the model child | kureha#441 |
| B. Today's events in the morning list | kureha#444 |
| C. The outside program fetches mail | kureha#443 |
| D. The outside program fetches events | kureha#445 |
| E. README: connect, disconnect, withdraw, what leaves the machine | kureha#446 |

The person decided on 2026-12-28, after slice A: the program and its repository (sections 1 and 6),
the second user account (section 7), and that they run the trial themself (section 11). Open: the
trial's result, on which the program waits, and the creation of the repository, which is asked
separately.

Google's pages were read on 2026-12-28, on developers.google.com only. What rests on a page that was
not read is marked **unread**. Nothing was tried against Google.

## 0. Can the connection be kept without connecting again every week? By the documents, yes

- "Using OAuth 2.0", "Refresh token expiration", ties the 7 days to one case: a project "configured
  for an external user type and a publishing status of 'Testing'".
- Way 1, **Personal mode** (one user, no verification, no consent screen to set up: "Configure the
  Google Workspace MCP servers"). Such a project "can't be transitioned to External (Testing or In
  production)", so it is not that case. No page read here states a lifetime for it; its help page is
  **unread**.
- Way 2, **External, "In production", not verified**: not "Testing", so not that case. For personal
  use "you don't need to submit it for review" ("Restricted scope verification"); one warning screen
  is passed once.
- What still ends a connection, by the same list: the person revokes it; six months unused; **a
  changed password (tokens with Gmail permissions)**; more than 100 tokens per client.

Way 1 first, way 2 as the fallback, the trial (section 11) as proof.

## 1. Existing tools

Not read at its source (**unread**): lieer (from a search result), app passwords, the secret iCal
address, vdirsyncer's permissions, and the terms of 2027-02-01.

| Tool | Finding | Enough? |
| --- | --- | --- |
| mbsync, any IMAP program, for Gmail | Google: the permission for IMAP is `https://mail.google.com/`, the full mailbox; the narrower one is only for Workspace administrators. An app password is probably no narrower (**unread**) | No: not read-only. Still right for other mail |
| lieer | Syncs labels both ways, can send (**unread**, a search result) | No |
| The calendar's secret iCal address with `curl` | Reads only, needs no project; but the whole calendar comes, and kureha would work out repeating events (**unread**) | Second choice |
| vdirsyncer | Not established whether it can ask for read-only (**unread**) | Not shown |
| **`gwscli`, Google's own command line**, generally available | Signs in, keeps and renews the credential, has a read-only sign-in, calls Google's MCP servers, prints JSON. Writes no Maildir, no event file, no "last good" | **Yes for the credential and all talk with Google**; not for putting down |

Decided: `gwscli`, with one small program of ours around it that runs a few fixed reads and writes
files. So no sign-in, network or MCP code is written. `gwscli` also meets the rule Google starts on
2027-02-01: "external AI agents or similar access tools" use its MCP servers or `gwscli`, not the REST
API (its definition is **unread**). Google warns that command shapes "might change without backward
compatibility": an answer without a needed field is a failure.

## 2. Where things are put, in what form

One folder `<out>` of the outside program:

- `mail/`, a Maildir: `KUREHA_MAIL_DIR`, as today. `mail.json`: `KUREHA_MAIL_STATUS` (section 3).
- `calendar.json`: `KUREHA_CALENDAR`, its full path.

**Mail stays a Maildir**, with a limit: the MCP server gives fields, and the original message only for
one with no attachment. So the program writes every message itself: `From`, `To`, `Cc`, `Date`,
`Subject`, the plain text, `Message-ID: <{Gmail message id}@gmail.invalid>`,
`References: <{Gmail thread id}@gmail.invalid>`. Google gives the date in RFC 3339 and kureha reads a
mail's `Date` in RFC 2822 alone, so the program turns it into that. Threads, "needs reply" and
"awaited" work from these. The sender's real `Message-ID` is missing, so phase 3 must tie a real reply
to its thread by the Gmail id. One mailbox is read by this or by mbsync, not by both.

**Events** are one file, replaced whole (written beside, renamed):

```json
{"interface": 1, "last_good": "2027-01-04T00:00:00Z", "failing": null,
 "from": "2027-01-04T00:00:00Z", "to": "2027-01-18T00:00:00Z",
 "events": [{"calendar": "made-up", "id": "made-up-1", "title": "Made-up meeting", "place": "", "notes": "",
   "start": "2027-01-04T01:00:00Z", "end": "2027-01-04T02:00:00Z", "all_day": false,
   "status": "confirmed", "answer": "accepted"}]}
```

An all-day event has dates in `start` and `end`, and `end` is the day after its last. Other attendees are
not put down. Every key is needed. `calendar` and `id` are not empty, and the pair stands once. `status` is
`confirmed`, `tentative` or `cancelled`; `answer` is `accepted`, `tentative`, `declined`, `needs_action`, or
empty (nobody was asked). A time has its zone; `end` is not before `start`, and `from` is before `to`. The
file is at most 4 MiB, no link, and its temporary file is made in the same folder. Anything else makes the
whole file one that does not read.

## 3. The last good fetch, and a failure

`mail.json` is `{"interface": 1, "last_good": <time or null>, "failing": <null or a word>}`; the
calendar file has the same keys. The word is one of `signed_out`, `permission`, `limit`,
`unreachable`, `format`, `other`, never free text. `last_good` moves only when every page was read and
written.

Built for mail (slice A):

- kureha takes `last_good` as "last read at" of the connector `mail-fetch` (`connector_read`), so the
  check for a stale connector (`KUREHA_STALE_MINUTES`) tells the person once per spell, **also when
  the program itself stopped**.
- The word stands in `position` of the same row (empty for none). A DM of its own kind (`Watch::Fetch`
  in `outbox.rs`) holds time and word; just before the send both are compared with the row. Changed, or
  when the row cannot be read, it is dropped and the next look queues one with the word of now. The
  told mark goes by the time alone: one DM a spell. A file that no longer gives a good fetch leaves the
  time in the row and replaces the word, by its own or by none. While the row could not be brought to
  what the file says, or the setting is gone and the row is still there, nothing is told by it.
- A file that is missing, does not read, is of another interface, never had a good fetch, or is over
  5 minutes ahead is a failed read: a log line, one DM past `KUREHA_UNREADABLE_MINUTES`, one when it
  reads again. The warning says which of these it is, and for a file that never had a good fetch, its
  word's sentence. `health.rs` keeps that reason with the source, the waiting DM holds it, and just
  before the send the two are compared, as for `Watch::Fetch`. A word that is not one of the six makes
  the file one that does not read. The detail goes to the log alone.
- A long outage can give both DMs, as for a mail folder.
- With the setting, "no new mail for 24 hours" is not told: good fetches prove more. Without it, it is.
- With `KUREHA_MAIL_STATUS` but no `KUREHA_MAIL_DIR`, mail is not connected: the start says that the
  setting has no effect, and nothing is read. The row is removed whenever either is missing.

Built for the calendar (slice B): the same, as the connector `calendar-fetch`, with words of its own. Events
of a file whose `last_good` is null or ahead are neither recorded nor shown. A list with no event of today,
made when the last good fetch is old, or when `from` to `to` does not hold the rest of the day, says that the
events are not known.

## 4. A changed or deleted event

- A row of `source_observation`, source `calendar`; `source_ref` is a hash of the calendar's id, then
  the event's id (an event id is unique only within its calendar, and a calendar's id is a mail
  address); `version` a hash of the content above. A change is a new row, once.
- Which events stand is the list of (`source_ref`, `version`) of the last good file, with its `from` and `to`, in `position` of
  the connector `calendar`, a row with no time beside that of `calendar-fetch`. Cancelled and declined ones
  are recorded and do not stand. One not in it is no longer shown. Its notes go with the expiry; its row with
  title, place and times stays in kureha's record until a forget, as a mail's subject does. No
  migration.
- What is shown (title, place, times) stands in `detail`, which the expiry leaves; `body` holds the
  notes alone. So an event that has not changed is still listed after `KUREHA_BODY_DAYS`.
- A file that does not read changes nothing; what is shown from an old file says as of when.
- The calendar is read, and its last good fetch judged, by a loop of its own, also with no mail
  connected.

## 5. "Forget"

- In kureha the row goes and a `deleted` row stays, as for a mail. A mail is kept out by its content
  and `Message-ID`; an event by its `source_ref` alone, so a later change does not bring it back.
- **The copy in `<out>` is not deleted by a forget**: kureha cannot write there. While the program
  runs, a mail file goes once it is older than the period (first value 14 days); an event is written
  again at each fetch while it is in the period. **While the program is stopped, both stay**, until
  the person deletes the folder. The original stays in Google. The answer to a forget and the README
  say this.
- `kureha calendar` lists the recorded events with the `source_ref` to forget each by.
- Not taken: a list of forgotten ids for the outside program, a second channel outwards.

## 6. In which repository

Decided: a new public repository, `suisya-systems/tsurube`, as for kureha#311. Its creation is asked
separately. kureha stays small, and the tree that promises to make no call to Google holds no code
that starts Google's tool. The price is one more repository for a few hundred lines.

## 7. Keeping the credential, and the files, from others

`gwscli` keeps its credentials in a folder of the user who signs in:
`~/Library/Application Support/gwscli/` on macOS, `~/.config/gwscli` on Linux (Google's agent set-up
guide for the Workspace command line).

- kureha and its model child run as the person's user, and on macOS the child may read files in
  general (`seatbelt.rs`). So nothing under that user is out of reach of both.
- Decided: **a second user account of the machine** for the program and `gwscli`, which keeps one
  sign-in per user. Its home is closed. `<out>` is its own, readable by a group kureha's user is in,
  writable by no one else. The system's scheduler runs it. This takes administrator rights once. The
  trial shows whether `gwscli` works for such a user.
- None of `gwscli`'s output reaches a log. Its usage reports are turned off.
- **The folders things are put in are kept from the model child** (slice F, kureha#441): through the
  refusal kureha has for folders (`desk_folder.rs`, both isolations), proved at each start.
  - Built: the folders of `KUREHA_MAIL_DIR`, so `<out>/mail`, with its `cur`, `new` and `tmp` also where these
    are links, and the folder of the file of `KUREHA_CALENDAR`, so `<out>` whole. Without that setting a
    `calendar.json` put there is open to the child, unless kureha was given the setting before.
  - kureha's user must be able to list every folder in them, `tmp` too: with one it cannot list, kureha
    runs without a model.

## 8. What the MCP servers give

- Generally available since 2026-11-24. The sign-in client must be marked as for an AI agent; Personal
  mode does.
- Gmail has 30 tools, 7 of them reading; used: `list_labels`, `search_threads`, `get_thread`. Calendar
  has 9; used: `list_calendars`, `list_events`.
- Free, with no billing account: 5,000 requests a day per product. A search counts 10 and gives at
  most 50 threads. So: every page is read at each run; a thread is read when it is new, when its count
  of messages changed, and once a day. At most 5 pages (250 threads); more is the failure `limit`, and
  the DM says to narrow the limits. The pause between runs is 10 minutes, or 6 minutes for each page
  if that is longer: at most 2,400 a day for searches at any size, the rest for threads. A run cut
  short moves no `last_good`.
- Google leaves out mail it holds for spam, confidential, encrypted or suspicious, not always saying
  so.
- Fetching passes the content to nobody but Google and the person's machine. **What kureha shows then
  goes to Discord**, since it is a DM: of an event its title, place and times, never its notes,
  calendar or the answer given; of a mail, as today, its subject (of one with none the id of its
  thread, which would be Gmail's thread id), sender and day, and the draft of a reply with its
  recipients, subject and text. To the model's provider, as today: the text of mails, nothing of an event. The README is to
  name all three (slice E).

**Two holds against writing, each enough by itself:** the permission (`gmail.readonly` and the
read-only calendar ones), and the fixed list of these five tools in the one place that starts
`gwscli`. `gwscli` is started with an environment of the program's own making, without
`GWSCLI_OAUTH_TOKEN`, and never with `--oauth_token`: so the sign-in that `auth status` judges is the
one the reads use. A permission off the list: nothing is fetched, the word is `permission`. Tests with
a stand-in `gwscli` show both refusals and the token variable taken out.

## 9. Signing in, and a lapsed connection

- `gwscli auth login gmail calendar --bundle=readonly` prints an address and waits 5 minutes on
  `127.0.0.1:<port>`. With no browser there, the person forwards the port with `ssh -L`, as Google
  says. Google's sign-in by code on another device does not cover Gmail or Calendar.
- Lapsed: the word is `signed_out`, and the DM says to check the sign-in. No scheduled run starts a
  sign-in.
- Withdraw: `gwscli auth logout`, or the Google Account's connections page.

## 10. The limits, and text aimed at the AI

- The limits are settings of the outside program: labels, period, senders; calendars, days ahead. They
  go into Google's search. A thread comes whole, so each message is judged again before it is written,
  by its own label ids (`list_labels` gives the id of a name; a name not found is a failure), its date
  and its sender. A message with the label `DRAFT` is dropped first of all. Of the others, one the
  person sent (label `SENT`) is kept in a thread with a message that stays, or an answer would not be
  seen. With no label set the program does not run.
- kureha takes a mail for the person's own by its `From` alone (`KUREHA_MAIL_SELF`), and a file in the
  Maildir carries no label. So only a message with the label `SENT` may reach it with an address of
  the person's in `From`: the program is given the same addresses, and does not write another one, or
  a forged sender could pass for the person's answer. Slice C settles how the program is given them.
- Tests have a thread of mixed labels, one with an unsent draft, and one with a message that has the
  person's address in `From` and no label `SENT`.
- The outside program has no model. An event goes to no model; its title is escaped like all words
  from outside. A stranger's invitation can put a misleading title into the morning list, no more.
- Mail is as today: its text can steer "needs reply" and a draft's words. The child has no tool, no
  MCP server and no network but its model's; nothing is sent in phase 2.

## 11. The trial

The person runs it themself, under the second account from the start: under their own user the token
would lie within reach of kureha and, on macOS, of its model child. It signs in read only, and after
8 days or more, with no new sign-in, reads once more. If that read fails, the same is tried with way 2
of section 0. No key, token, mail or event is given to anyone, and none goes into an issue or a
repository. The result is open; the outside program is built only after it.
