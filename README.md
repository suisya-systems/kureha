# kureha

kureha is a resident program that reads [makiba](https://github.com/suisya-systems)'s pending
decisions through `makiba screen model` and talks to one person about them in a Discord DM.

## What it does today

- Records each pending entry it sees in its own SQLite file (`kureha`, `kureha order`,
  `kureha events`).
- `kureha bot` answers the person's DM only: it sends the pending list (with a one-line "why now"
  from a model you configure), tells the person once when makiba cannot be read for 10 minutes
  and once when it can be read again, and refuses model calls beyond a daily cap.
- Stops everything at once, without asking the model, on a stop word or the stop button.

## Install

```sh
cargo install --path .
kureha service install
systemctl --user daemon-reload
systemctl --user enable --now kureha.service
```

`kureha service install` writes `$XDG_CONFIG_HOME/systemd/user/kureha.service` (default
`~/.config/systemd/user/`). It runs this executable's `bot` with `Restart=on-failure` and reads
the settings file below. It prints the two `systemctl --user` lines and does not run them. On a
host without systemd it says so and exits non-zero. `kureha service uninstall` removes the unit.

### macOS

```sh
cargo install --path .
kureha service install
```

`kureha service install` writes a LaunchAgent,
`~/Library/LaunchAgents/io.github.suisya-systems.kureha.plist`, and prints the two `launchctl`
lines to run; it does not run them. The service starts at login and starts again after a failure
(at most once a minute), not after an ordinary end. It runs this executable's
`bot --env-file <the settings file below>`: kureha reads that file itself, and the LaunchAgent
holds none of its values. Write each value on one line; a form kureha would not read as systemd
does (a continuation, a quote left open) stops the start and names the line.

The output is in `~/Library/Logs/kureha/kureha.log`, with what came before in `kureha.log.1`;
each holds at most 5 MiB. `kureha service uninstall` removes the LaunchAgent and prints the
`launchctl bootout` line; the logs stay. A service gets a short `PATH`
(`/usr/bin:/bin:/usr/sbin:/sbin`), so set `PATH` in the settings file; on macOS `kureha doctor`
has a `service` line that says what the service would be missing.

## The settings file

`$XDG_CONFIG_HOME/kureha/env` (default `~/.config/kureha/env`), one `NAME=value` per line:

```
KUREHA_PERSON_ID=<your Discord user id>
KUREHA_MODEL=["your-model-command","arg"]
PATH=/home/you/.cargo/bin:/usr/local/bin:/usr/bin:/bin
```

Set `PATH` to absolute directories that hold `makiba` and your model command: a systemd user
service does not inherit your shell's `PATH`. `kureha doctor` has a `service` line that says what
the service would be missing from this file; its other lines judge the shell it runs in.

The model child runs with a fresh, empty `HOME` of its own (the only place it may write), so it
does not see your own sign-in of the model CLI. Pass its credential by name: for `claude -p`, run
`claude setup-token` once in your own shell and add

```
CLAUDE_CODE_OAUTH_TOKEN=<the token it printed>
KUREHA_MODEL_ENV=CLAUDE_CODE_OAUTH_TOKEN
```

(or `ANTHROPIC_API_KEY=...` and `KUREHA_MODEL_ENV=ANTHROPIC_API_KEY`). `KUREHA_MODEL_ENV` names,
separated by commas, the variables passed to the model child besides `PATH` and `LANG`.

`kureha bot` runs on Linux and on macOS. On both the model child cannot open the database or the
token, and reaches the network only through the bot, which passes it on to the model's API host
alone; where the bot cannot make sure of that at start, it does not start. On macOS one gap is left:
the child can also reach a program that listens on the Mac's own address at exactly the port the
bot picked for it.

Optional: `KUREHA_DAILY_CAP` (model calls a day, default 200), `KUREHA_MAIL_DAILY_CAP` (how many of
those calls judging mail and writing drafts may take together; default 120, or three fifths of
`KUREHA_DAILY_CAP` when that is less), `KUREHA_UNREADABLE_MINUTES` (default 10), `KUREHA_MAIL_SILENT_HOURS` (default 24: hours with no new
mail in the mail folders before a DM asks you to check the program that fetches it), `KUREHA_LIST_TIMES` (morning list times, `HH:MM` separated by commas, default
`09:00`), `KUREHA_NON_URGENT_CAP` (morning lists and returns a day, default 3), `KUREHA_DB`. The Discord bot token is not in this file: put it alone in
`$XDG_CONFIG_HOME/kureha/discord-token`, readable by you only (`chmod 600`), or name another file
with `KUREHA_DISCORD_TOKEN_FILE`.

## doctor

`kureha doctor` checks, in one run, everything the bot needs to start (person id, model command,
token file, makiba on `PATH`, database), one line per check, and exits non-zero if any failed. It
never prints the token and never calls Discord. A `service` line judges the settings file as the
service would read it; on Linux it prints no value of that file, and it is left out where there is
neither that file nor an installed unit. On the model line it also says, in Japanese,
whether the model command runs with its web fetch, web search and shell tools off (for
`claude -p`: `--tools ""` or `--disallowedTools Bash WebFetch WebSearch`, with
`--strict-mcp-config`); where it cannot tell, the line starts with `WARN` and says so.

It also names, in Japanese, the settings without which the bot starts and then does nothing:

- `money settings`: `KUREHA_MONEY_CURRENCY`, `KUREHA_MONEY_CAP_DAY`, `KUREHA_MONEY_CAP_MONTH`,
  `KUREHA_MODEL_NAME` and `KUREHA_MODEL_PRICES` (with a price for that model in the caps'
  currency). Without any one of them no model is ever called.
- `KUREHA_MODEL_ENV`: a variable it names that is not set.
- `mail`: `WARN` with no `KUREHA_MAIL_DIR`; `FAIL` when a folder of it cannot be read, or
  `KUREHA_MAIL_SELF` holds no address. No mail is opened.

`kureha bot` refuses to start (a Japanese line names what is missing) unless `KUREHA_MODEL` is read
that way as tools-off, whether it says "tools on" or "cannot tell". For `claude -p` the read was
written for Claude Code 2.1.353 (the version the person reported; the flags `--model` and
`--setting-sources` are known ones). A program other than `claude`, such as a local model with no
tools, starts only when you declare it by name in `KUREHA_MODEL_NO_TOOLS` (names separated by
commas, each equal to the first word of `KUREHA_MODEL` as written). kureha does not check the
claim, and a declaration naming `claude` is ignored. `kureha doctor` says the declaration, or
where to make it.

## Stop and resume

Send the DM `stop`, `停止`, `止めて` or `ストップ` (the whole message), or press the stop button.
kureha kills every running model call and answers no more model work. To open it again, send the
whole message `resume` (any case) or `再開`. A restart does not resume it: a stopped kureha stays
stopped across `systemctl --user restart kureha.service`, and on macOS across
`launchctl kickstart -k gui/<your uid>/io.github.suisya-systems.kureha`.
