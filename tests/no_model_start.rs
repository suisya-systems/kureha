//! kureha#335, by the built program alone: a start whose folder of the outside program cannot be kept
//! from the model goes on without a model, and says so in its log; and `kureha doctor` fails while
//! the last start ran no model.
//!
//! The start here is ended by a money cap that is no amount. The caps are read after the isolation
//! and before the bot connects to anything, so nothing is connected to and nothing is left to stop.
//! What the running bot then does is held by `no_model_child.rs`.

mod common;

use kureha::store;
use rusqlite::Connection;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const NO_MODEL_RUNS: &str = "この起動ではモデルを動かしません";

/// The events in the record: a start with no model, its reason as the reference, and the first one
/// with a model after it.
const NO_MODEL: &str = "no_model";
const MODEL_AGAIN: &str = "model_again";

/// The reasons by their word in the record, and a part of what doctor says of each. The last is one
/// that this kureha does not know.
const REASONS: [(&str, &str); 14] = [
    ("unset", "KUREHA_DESK_DIR がありません"),
    ("not_a_path", "フォルダのパスとして使えません"),
    ("not_there", "フォルダがありません"),
    ("too_wide", "調べもの係だけのフォルダに直してください"),
    ("too_wide_recorded", "含まれているものを外へ移すか"),
    ("within", "ほかの場所に作った"),
    ("within_recorded", "システムのフォルダか"),
    ("name", "フォルダの名前を英数字に変え"),
    ("name_recorded", "パスの途中のリンクを元に戻すか"),
    ("unlisted", "中を確かめられません"),
    ("second_name", "ハードリンク"),
    ("opened", "隔離した試しの子プロセスが開けました"),
    ("unproven", "確かめられませんでした"),
    ("of_another_version", "確かめられませんでした"),
];

struct Case(PathBuf);

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Case {
    fn new(name: &str) -> Case {
        let root = std::env::temp_dir().join(format!("kureha-335-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "store", "token"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let case = Case(root.canonicalize().unwrap());
        private(&case.0.join("token/discord"), "token\n");
        case
    }

    fn db(&self) -> PathBuf {
        self.0.join("store/kureha.db")
    }

    fn open(&self) -> Connection {
        store::open(&self.db()).unwrap()
    }

    /// The built program with a cleared environment, made-up files and `env`.
    // The built program ends by itself: `doctor` has a deadline for each wait, and every start here
    // has a wrong setting.
    #[allow(clippy::disallowed_methods)]
    fn kureha(&self, command: &str, env: &[(&str, &str)]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_kureha"))
            .arg(command)
            .current_dir(&self.0)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.0.join("home"))
            .env("TMPDIR", std::env::temp_dir())
            .env("KUREHA_DB", self.db())
            .env("KUREHA_DISCORD_TOKEN_FILE", self.0.join("token/discord"))
            .env("KUREHA_PERSON_ID", "1")
            .env("KUREHA_MODEL", r#"["/bin/echo"]"#)
            .env("KUREHA_MODEL_NO_TOOLS", "/bin/echo")
            .envs(env.iter().copied())
            .output()
            .unwrap()
    }

    /// The `last start` lines of `kureha doctor`.
    fn last_start(&self) -> Vec<String> {
        let out = self.kureha("doctor", &[]);
        let said = String::from_utf8(out.stdout).unwrap();
        let of_it = |l: &&str| l.contains(" last start: ");
        said.lines().filter(of_it).map(String::from).collect()
    }
}

fn private(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn a_start_with_no_folder_goes_past_the_isolation_with_no_model() {
    if !common::sandbox_gate("a_start_with_no_folder_goes_past_the_isolation_with_no_model") {
        return;
    }
    let case = Case::new("start");
    let desk = ("KUREHA_DESK", r#"["/bin/echo"]"#);
    let out = case.kureha("bot", &[desk, ("KUREHA_MONEY_CAP_DAY", "much")]);
    let said = String::from_utf8(out.stderr).unwrap();
    assert!(!out.status.success(), "the bot started: {said}");
    let line = said.lines().find(|l| l.contains(NO_MODEL_RUNS));
    let line = line.unwrap_or_else(|| panic!("no line says that no model runs: {said}"));
    assert!(line.contains("KUREHA_DESK_DIR がありません"), "{line}");
    assert!(!said.contains("起動しません"), "{said}");
    // What ended it came after the isolation.
    let last = said.trim_end().lines().last().unwrap();
    assert!(last.contains("KUREHA_MONEY_CAP_DAY"), "{said}");
    // It did not run, so it is not the last start that did.
    let events: i64 = case
        .open()
        .query_row(
            "SELECT count(*) FROM event WHERE kind IN (?1, ?2)",
            [NO_MODEL, MODEL_AGAIN],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(events, 0);
    assert_eq!(case.last_start(), Vec::<String>::new());
}

#[test]
fn doctor_fails_from_a_start_with_no_model_until_one_with_a_model() {
    let case = Case::new("doctor");
    let now = jiff::Timestamp::now();
    let mut wrong = Vec::new();
    drop(case.open());
    assert_eq!(case.last_start(), Vec::<String>::new(), "a new record");
    for (word, said) in REASONS {
        store::append(&case.open(), now, NO_MODEL, word, "").unwrap();
        let lines = case.last_start();
        let right = lines.len() == 1
            && lines[0].starts_with("FAIL last start: このシェルの記録では、")
            && lines[0].contains(said)
            && lines[0].contains("KUREHA_DESK_DIR")
            && !lines[0].contains(case.0.to_str().unwrap());
        if !right {
            wrong.push(format!("{word}: {lines:#?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");

    // The service's settings name the same record: one line speaks of both. Then another record.
    let settings = case.0.join("home/.config/kureha/env");
    let same = format!("KUREHA_DB={}\n", case.db().display());
    private(&settings, &same);
    let lines = case.last_start();
    assert_eq!(lines.len(), 1, "{lines:#?}");
    let both = "FAIL last start: サービスとこのシェルの記録では、";
    assert!(lines[0].starts_with(both), "{lines:#?}");
    let other = case.0.join("store/other.db");
    let conn = store::open(&other).unwrap();
    store::append(&conn, now, NO_MODEL, "unlisted", "").unwrap();
    private(&settings, &format!("KUREHA_DB={}\n", other.display()));
    let lines = case.last_start();
    assert_eq!(lines.len(), 2, "{lines:#?}");
    let service = &lines[0];
    assert!(service.contains(": サービスの記録では、"), "{lines:#?}");
    assert!(service.contains("中を確かめられません"), "{lines:#?}");
    assert!(lines[1].contains(": このシェルの記録では、"), "{lines:#?}");

    store::append(&conn, now, MODEL_AGAIN, "bot", "").unwrap();
    store::append(&case.open(), now, MODEL_AGAIN, "bot", "").unwrap();
    assert_eq!(case.last_start(), Vec::<String>::new(), "a model again");
}
