# kureha from a prebuilt executable

Status: the design of kureha#362, approved by the person on 2026-12-28. NOT a description of what is
built. Built are slice A, `kureha --version` and the check that starts a finished file (section 4,
point 2), slice B, the script that makes the archive (section 6), slice C, the workflow, which has
been rehearsed by hand (section 6), and slice F. There is no release yet, and the steps of section 5
are not in the README yet. The other slices are Issues of their own (section 7).

What rests on a page that could not be read, or on a run that only GitHub can do and that has not
been done, is marked **unproven**. The rehearsal (section 6) is no release: it skips attest and
draft.

## 1. Which machines

Four files, each built and tested on a machine of its own kind:

| File for | Built on | Suite run on | The file started on |
| --- | --- | --- | --- |
| macOS, Apple silicon | `macos-26` | `macos-26` | `macos-26`, `macos-15` |
| macOS, Intel | `macos-26-intel` | `macos-26-intel` | `macos-26-intel`, `macos-15-intel` |
| Linux, x86-64 | `ubuntu-22.04` | `ubuntu-24.04` | `ubuntu-24.04`, `ubuntu-22.04` |
| Linux, ARM64 | `ubuntu-22.04-arm` | `ubuntu-24.04-arm` | `ubuntu-24.04-arm`, `ubuntu-22.04-arm` |

- GitHub lists all of these as standard runners for public repositories.
- **Intel Macs have an end.** GitHub: it "will no longer support this architecture on macOS after the
  macOS 15 runner image is retired in Fall 2027". From then on an Intel file could not be started on
  its own kind of machine, so it is no longer released.
- **The Ubuntu 22.04 runners have an end too.** GitHub removes `ubuntu-22.04` and `ubuntu-22.04-arm` on
  2027-04-17, and jobs on them already fail on 2027-03-23, 03-30, 04-06 and 04-13 (actions/runner-images,
  issue 14254). What the Linux files are built on afterwards is decided in kureha#528.
- **Linux: glibc, built on Ubuntu 22.04**, so the file needs glibc 2.35 or later. The bigger limit is
  not the file but the kernel: the model child's isolation needs Landlock ABI 3 (kernel 6.2,
  `MIN_ABI` in `src/bot/isolate.rs`), in a file built on the machine as well.

| Linux system | Kernel, glibc | The bot starts |
| --- | --- | --- |
| Ubuntu 24.04 | 6.8 or later, 2.39 | yes, after one step for AppArmor (below) |
| Ubuntu 22.04, desktop kernel (HWE) | 6.8, 2.35 | expected; the start check shows it if the runner has that kernel |
| Ubuntu 22.04, server kernel | 5.15 | no |
| Debian 13 | 6.12, 2.41 | expected, not tried |
| Debian 12 | 6.1, 2.36 | no, unless a newer kernel is installed |
| RHEL 10 | 6.12, glibc not read | expected, not tried |
| RHEL 9 | 5.14 | not expected (a backport was not looked for) |
| Alpine, NixOS | no glibc in the usual place | no |

- Ubuntu 24.04 holds unprivileged user namespaces back by default, so the network bound fails there
  until the person allows it. The Linux archive holds an AppArmor profile, `apparmor-kureha`, that
  allows it for `~/.local/bin/kureha` alone, rather than the switch for the whole machine that CI
  uses. It is for one person's file: their home folder is written in it before it is loaded, by the
  command in its comment, since a rule for every home folder would let each user of the machine put a
  program of their own there. The start check loads it from the archive in the same way, and README
  names that file. Its text comes from
  Ubuntu's example for Chrome. In the rehearsal (section 6), on Ubuntu 24.04, x86-64 and ARM64, the
  file was refused without the profile and started with it. If no such profile works, the person is
  asked before README gives the switch for the whole machine. Its limit: whoever can write that file
  as the person can use what the profile allows.
- Not chosen: a static musl file. It would also start on Alpine, but musl is a libc kureha's tests
  have never run with, and those systems mostly lack the systemd that `kureha service` needs.

## 2. macOS and a downloaded file

| | A. No Apple account (chosen for now) | B. Signed and notarized |
| --- | --- | --- |
| Cost | none | 99 USD a year, and the person's identity checked by Apple |
| Download with `curl` | expected to run with no extra step (tried by the person before the first release) | the same |
| Download with a browser | one written line first: `xattr -d com.apple.quarantine <file>`, after the checksum was checked | expected to run (**unproven**: Apple's notarization pages could not be read) |
| Secrets in GitHub | none | a signing certificate and a key to Apple, held by the workflow |
| Who vouches | GitHub's attestation (section 3) | the same, and Apple |

Apple's support staff write that `curl` does not mark what it downloads for quarantine, and that `tar`
does not carry the mark to what it unpacks. They also write that when else macOS checks a file is not
documented. So A gives `curl` as the way, and the person tries it once on their own Mac before the
first release is published. Apple silicon runs only signed code; the linker adds the needed
signature without an identity, and the start check on Apple silicon shows it holds.

A can become B later: only the workflow changes, and nothing the person installed has to be redone.

## 3. Who starts a release, and what the workflow may do

1. A pull request raises `version` in `Cargo.toml` (and `Cargo.lock`) and lands as usual.
2. The person pushes the tag `v<version>` on that commit of `main`. This starts the workflow.
3. Started by a tag, the workflow stops if the tag is not `v` + the version in `Cargo.toml`, or the
   commit is not on `main`. Then it runs the suite, builds, packs, starts each file, attests, and
   makes a **draft** release, which the public does not see.
4. The person reads the draft and presses "Publish release". Nothing publishes by itself.

Permissions, job by job:

| Job | Runs the repository's code | Permission |
| --- | --- | --- |
| check, suite, build, start | yes | `contents: read` |
| attest | no, only hashes files | `contents: read`, `id-token: write`, `attestations: write` |
| draft | no, only uploads files | `contents: write` |

- `contents: write` is the smallest permission that makes a release. It could also move an unprotected
  tag or branch, so the job that has it runs no build and none of the repository's scripts.
- Only GitHub's own actions (`actions/*`, by major version as in `ci.yml`), no secret, and no build
  cache, since a cache filled by another run could reach a released file.
- The workflow runs on a pushed `v*` tag and by hand (`workflow_dispatch`). By hand it is a
  **rehearsal**: every job but attest and draft, and no check of a tag, since there is none. Its files
  call themselves `kureha <version in Cargo.toml>-rehearsal`, so none passes for a release.
- **What this does not hold:** GitHub cannot tell the person from a program using the person's login.
  makiba's denials keep its agents from pushing a tag; a required reviewer in GitHub would be passed
  with the same login, so it is no guard here.
- One setting is asked of the person: "immutable releases" on. After publishing, neither the files nor
  the tag can then be changed.

Not chosen: publishing with no press by the person (a bad build would be public at once), and a
release for each landing on `main` (an update can change the record, section 5).

**The name of a release.** `kureha --version` prints `kureha 0.1.0` for a released file, and
`kureha 0.1.0 (not a release build)` for any other. The workflow gives the name in the variable
`RELEASED_AS` (`0.1.0`, with no `v`) when it builds the file, and only then: the suite runs without it,
since `tests/version.rs` holds the other line. A build between two releases cannot pass for one.

**What the person can check.** Each release holds the four archives and `SHA256SUMS`. `shasum -a 256`
(macOS) or `sha256sum` (Linux) shows that the download is whole. That it is the file this repository's
workflow made is shown by GitHub's attestation:
`gh attestation verify <archive> --repo suisya-systems/kureha --signer-workflow suisya-systems/kureha/.github/workflows/release.yml`.
It needs GitHub's `gh` program; the manual does not say whether `gh` must be signed in.

## 4. The isolation in the prebuilt file

It is the same source with the same compiler (`rust-toolchain.toml`, `--locked`), and nothing in it
is chosen by where it was built: the kernel's Landlock version, the mounts and the paths are read at
each start. Two things can differ: the release build (CI tests a debug build), and two kinds of
machine that the daily CI (`ci.yml`) does not run and the release workflow does: Intel Mac and ARM
Linux. Three checks:

1. **The whole suite, as a release build, on each of the four kinds**, in the release workflow. It
   holds the tests that try to break out. On Linux this job lifts AppArmor's hold for the whole
   runner first, with the same step as `ci.yml`: the test programs are at paths no profile names.
   In the rehearsal (section 6) it passed on all four.
2. **The packed file itself is started on each machine of section 1**, in jobs of their own where that
   hold stays on and only the archive's profile is loaded, by `scripts/release-check.sh`, with a
   cleared environment, a made-up token and no Rust on its `PATH`. No Discord and no model is called:
   the start is ended by a money cap that is no amount, which is read after the isolation and the
   network bound have been proven and before the connection to Discord (`bot::start` in
   `src/bot/mod.rs`).
   It requires:
   - `--version` prints exactly the release's line;
   - `doctor` has a line that begins with exactly `ok   KUREHA_MODEL:`, the colon included (the line
     of `KUREHA_MODEL_ENV` is another one). It is said only after the network bound held a throwaway
     child;
   - `bot` ends naming `KUREHA_MONEY_CAP_DAY`, and no line says that the bot does not start for lack
     of isolation or that no model runs;
   - before that last line, `bot` says that the network bound held a throwaway child. It says so
     itself, ahead of the caps (`src/main.rs`);
   - control 1, on the normal path: the very same start, with a temp folder that is not there
     (`TMPDIR`), ends naming the isolation and that folder, and never the cap. So this path goes
     through the isolation before the cap, and a file that skips it does not pass. The build of the
     isolation and its proof on a throwaway child are one function (`Isolation::built`), whose
     failure ends the start;
   - control 2, on the path without a model: the same start with a look-up program but no folder for it
     says that no model runs and only then names the cap. That line comes only after the isolation was
     built and proven without the folder (`desk_folder::for_bot_or_no_model`).

   What it cannot see from outside:
   - that the proof inside that function, or the one of the network bound, still tries everything.
     The suite of point 1 holds that, from the same commit.
3. **On the person's machine each start proves it again**, as today: a throwaway child must be refused
   the record, the token, the keys and the outside network, or the bot does not start.

Found on the way: on Linux `kureha doctor` tries the network bound but not Landlock. On Debian 12 it
can be all `ok` and the bot then does not start (slice E).

## 5. Install, update, go back

**No reviewer has read these steps as they stand here.** They were changed after the last review of
this design. They are read in a design round of their own before they go into the README (slice D).

- The file goes to `~/.local/bin/kureha`, a plain file and no link: the service's definition holds the
  path `kureha service install` was run from, so with the path unchanged an update needs no new
  install of the service.
- **Update:**
  1. Send the DM `stop` and wait for its answer. This writes the gate closed and cancels every waiting
     send in the record itself (`gate_closed` in `src/store.rs`). If the answer says that something
     could not be recorded, do not update now.
  2. End the service, and see that `pgrep -f 'kureha bot'` prints nothing.
  3. **Copy the record** beside itself as `kureha.db.before-update`. The model is kept from every file
     there whose name begins with the record's, so the copy must have this name and place. If a
     `kureha.db-journal` is there, a write was cut off: run `kureha events` once with the file in use
     so far, which completes it, before the copy.
  4. Move `kureha` to `kureha.previous` and put the new file in its place.
  5. `kureha doctor`, with the service's settings loaded. It brings the record to the new form, as
     every command that opens the record would.
  6. Start the service, and send `resume`.
  7. Once the new kureha is to stay, delete `kureha.db.before-update`: it still holds what is forgotten
     later.

  The record is apart from the program (`~/.local/state/kureha/`), so an update keeps it.

  Once, at the first start of a kureha that has kureha#460, the buttons already in Discord, except stop,
  answer that they can no longer be used, and each reminder that waits, or was told and is still open,
  comes once more with buttons that work. The same happens after an older record was put back; a
  reminder deleted less than 24 hours before is then in the list of `お知らせ`, to be taken back there
  (kureha#493).

  A start that finds an older record put back, or cannot tell, also holds what would go out by itself once
  the kureha has kureha#475: it cancels every waiting send, voids every approval that could still lead to a
  send, closes the gate and says so in one DM. `resume` opens the gate, and each draft that waits is shown again. An update
  from a kureha without kureha#460 to one with both starts so once.
- **The mark.** `kureha.db.mark` stands beside the record from that start on. By it the bot sees at its
  start that an older record was put back (`src/gate/life.rs`). Where `KUREHA_DB` names a link, or a link
  is on its path, the mark stands beside the real file: `realpath <the record>` prints that file, and the
  mark is its name with `.mark`. It is not copied and not moved with a record. **Delete it before the
  start** in the three cases the bot may not see: a whole folder, disk or machine was put back; the copy
  was made while kureha ran; or a kureha without kureha#460 was used on the record in between (the next
  point). Without the mark a start always takes the record as an older one that was put back.
- **Back, when the older kureha still reads the record** (its form did not change): `stop` if it
  answers, end the service, `pgrep` as above, put `kureha.previous` back, start. The older kureha goes
  on with the same record, as after any restart. A `resume` that got no answer may have opened the
  gate all the same (`src/bot/resume.rs` writes it first), and then what waits is sent at the start.
  Who does not want that first asks the record, `sqlite3 -readonly <the record> 'SELECT open FROM gate
  WHERE id = 1'`: `0` is closed.

  When `kureha.previous` does not have kureha#460: the buttons the newer one sent do nothing there, except
  stop. Its own buttons carry nothing, so the newer one refuses them later. **Delete the mark (above)
  before a kureha with kureha#460 is started on this record again.** With the mark left there, that start takes the record as one that only went on, and the
  reminders asked for in between get no new button.
- **Back, when it does not** ("database has schema version N; this kureha knows up to M"): only with the
  copy of step 3, and **only while the new kureha has not been used**: it has sent no DM since the
  update, no button was pressed, nothing was approved on a page, and no command of the person changed
  what the record holds since the copy (`kureha forget`, `kureha pin set`, `kureha pin unlock`,
  `kureha folders --open` with a code). That
  `kureha doctor` in step 5 brought the record to the new form does not count. This is the case of a new
  kureha that does not start or does not come online.
  1. End kureha as above.
  2. The copy must answer `0` to the question above. With another answer, or with no `sqlite3` (macOS
     has it; on Linux it is a package), the copy is not used.
  3. If a key was put into the outside program's folder since the update: withdraw it where it was
     issued and delete its file. It is not moved elsewhere, where the model could read it. A new key is
     made only after README's steps for that folder have been done again.
  4. Move `kureha.db` aside as `kureha.db.newer`. If a `kureha.db-journal` is there, move it with it, as
     `kureha.db.newer-journal`: left where it is, it would be written into the older record. Copy
     `kureha.db.before-update` to `kureha.db`, put `kureha.previous` back, start, send `resume`.
- **Once the new kureha has been used, there is no way back over a change of form**, and README says so
  before the update. A kureha that has kureha#460 (slice F) refuses the buttons from before, but the older
  one gone back to may not have it. And under a kureha without kureha#475 the older record itself acts at
  its start: it offers again an approval that was sent since, sends what waited in the copy, and undoes a
  stop. With kureha#475 it does none of that. What was forgotten is back under either, and a PIN lock
  undone; kureha#475 says so in its DM. So this stays closed unless both versions, the new one and the one
  gone back to, have kureha#460 and kureha#475.
  A fault found later is mended by a newer release. A release that changes the form says so in its
  notes.

## 6. What the archive holds, and the rehearsal

- `kureha-<version>-<system>.tar.gz` holds `kureha`, `LICENSE` and `THIRD-PARTY-LICENSES.txt`, and on
  Linux `apparmor-kureha`. Handing out an executable means handing out the 155 libraries built into the
  Linux x86-64 one (counted on 2026-12-28), and most of their licences ask that their text goes along.
  All 155 carry a licence file in their source, so the third file is put together from those by
  `scripts/release-pack.sh`, for each system, with the notices of Rust's own library, which the
  compiler comes with. `<system>` is `macos-arm64`, `macos-x86_64`, `linux-x86_64` or `linux-arm64`.
- Before the first tag, the workflow is run once by hand and its log is read: four suites, eight
  starts, four archives. The workflow can be started by hand only once it is on `main`.
- The rehearsal was run on `main` at 0f729d9 on 2027-01-02
  ([run 53282857916](https://github.com/suisya-systems/kureha/actions/runs/53282857916)): the four
  suites passed, the four archives were built, the eight starts passed, and attest and draft were
  skipped.
- The step "See the file refused without the AppArmor profile" was read in the log of run 53152810807.
  On both Ubuntu 24.04 machines, x86-64 and ARM64, the line `FAIL KUREHA_MODEL:` named the same stage,
  the id maps (`NO_MAPS` in `src/bot/netns.rs`), with "Permission denied (os error 13)". The step
  accepts that stage alone. When it fails on a later Ubuntu, read that line again before the step is
  changed.

## 7. The slices

| Slice | What |
| --- | --- |
| A, built with this document | `kureha --version`; `scripts/release-check.sh` |
| B, built (kureha#458) | `scripts/release-pack.sh`: the archive, the licences and the AppArmor profile |
| C, built (kureha#461) | `.github/workflows/release.yml`, landed by the person's own hand; its proof is the rehearsal |
| D, after C and the first draft release | README: install, check, update, go back, each command run as written on the draft release |
| E | `kureha doctor` tries Landlock on Linux |
| F, built (kureha#460) | A button never acts on another record than its own after an older record was put back |
