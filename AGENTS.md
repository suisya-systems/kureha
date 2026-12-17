# kureha

## What kureha reads from makiba

- kureha reads makiba only through `makiba screen model`, never makiba's database or files.
- The output is `{"interface": N, "model": {...}}`. kureha reads interface 2 and refuses any other,
  and an output with no `"model"` part, saying which it got and which it reads (`src/error.rs`).
- Where the fields kureha uses sit (`src/screen.rs`):
  - `interface`: at the top level, beside `model`.
  - `model.answers.entries[]`: the pending questions (`id`, `task_id`, `project`, `age_s`,
    `recommended_answer`, `stop_kind`, `heading`, `issue`). `heading` is the kind and the question
    in the person's words, one line; kureha shows it, trimmed, with the recommended answer on the
    entry's DM line, and an entry without one (or with a non-text one) keeps the line without it.
    `issue` is an object (`number`, `repo`, ...) in
    the real output; kureha's ref is `<project>#<number>`.
  - `model.merges[]` and `model.hand_merges[]`: pending merges. `hand_merges` is sent only when it
    has something to say, so it can be absent. A real capture with entries there is still missing.
  - `model.ready.not_ready[]`: work that cannot start yet (`ref`, `kind`, `reason`).
- Fixtures under `tests/fixtures/` are real captures of that output, never a shape written from
  memory: each carries a `_captured` line (makiba version, date), and `tests/screen_shape.rs`
  refuses a fixture without it, or without the `model` wrapper. Refresh `screen_model_real.json`
  with `scripts/capture-screen-model.sh` on the host where makiba runs (a worker cannot run
  makiba). A fixture whose values had to be set by hand (such as a `ready` reason, which the
  capture replaces by `<text>`) keeps the real shape and says so in its capture line.
- No name, path or host of anyone's machine goes into a fixture.
