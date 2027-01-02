//! kureha#342, beside `folder_way_back.rs`: the model's command, missing while a folder around it was
//! set, is run by its bare name once it is back, as the bot runs a model, and not another of that name.

mod common;

use kureha::bot::isolate::Isolation;
use kureha::bot::{ChildModel, Children, Model};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

/// Tells the second process to start.
const TRY: &str = "KUREHA_TEST_WAY_BACK_RUN";
const CAME: &str = "<<came>>";
const TOOL: &str = "way-back-model";
/// The hang watchdog of a model child.
const WATCHDOG: Duration = Duration::from_secs(20);

struct Case(PathBuf);

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A command in `dir` that says `word`.
fn tool(dir: &Path, word: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(TOOL);
    std::fs::write(&path, format!("#!/bin/sh\necho {word}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

impl Case {
    fn new(name: &str) -> Case {
        let root = std::env::temp_dir().join(format!("kureha-342e-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["home", "store", "temp", "token", "desk/bin"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        let token = root.join("token/discord");
        std::fs::write(&token, "token\n").unwrap();
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
        Case(root)
    }

    // Each ends by itself: a start of the built program has a wrong person's id, and every wait of the
    // second process has a deadline.
    #[allow(clippy::disallowed_methods)]
    fn run(&self, program: &Path, args: &[&str], path: &str, more: (&str, &Path)) -> Output {
        Command::new(program)
            .args(args)
            .current_dir(&self.0)
            .env_clear()
            .env("PATH", path)
            .env("HOME", self.0.join("home"))
            .env("TMPDIR", self.0.join("temp"))
            .env("KUREHA_DB", self.0.join("store/kureha.db"))
            .env("KUREHA_DISCORD_TOKEN_FILE", self.0.join("token/discord"))
            .env("KUREHA_MODEL", format!("[\"{TOOL}\"]"))
            .env("KUREHA_MODEL_NO_TOOLS", TOOL)
            .env("KUREHA_PERSON_ID", "nobody")
            .env(more.0, more.1)
            .output()
            .unwrap()
    }
}

/// Not a test of its own: the second process of the other.
#[tokio::test]
async fn in_a_process_of_its_own() {
    if std::env::var_os(TRY).is_none() {
        return;
    }
    let isolation = match Isolation::for_bot() {
        Ok(isolation) => isolation,
        Err(e) => {
            println!("{CAME}no model: {e}");
            return;
        }
    };
    let answer = ChildModel::isolated(vec![TOOL.into()], isolation)
        .ask_within(&Arc::new(Children::new()), String::new(), WATCHDOG)
        .await;
    println!("{CAME}{answer:?}");
}

#[test]
fn the_command_come_back_is_run_by_its_bare_name() {
    if !common::sandbox_gate("the_command_come_back_is_run_by_its_bare_name") {
        return;
    }
    let mut wrong = Vec::new();
    for (name, path) in [
        ("nowhere", "{root}/desk/bin:/usr/bin:/bin"),
        ("later", "{root}/desk/bin:{root}/second:/usr/bin:/bin"),
        // The bot finds the one in `second`; a child starts elsewhere and does not.
        ("relative", "second:{root}/desk/bin:/usr/bin:/bin"),
    ] {
        let case = Case::new(name);
        let path = path.replace("{root}", case.0.to_str().unwrap());
        if name != "nowhere" {
            tool(&case.0.join("second"), "from-second");
        }
        let desk = case.0.join("desk");
        let bot = Path::new(env!("CARGO_BIN_EXE_kureha"));
        let first = case.run(bot, &["bot"], &path, ("KUREHA_DESK_DIR", &desk));
        let said = String::from_utf8(first.stderr).unwrap();
        assert!(
            said.contains("モデルのコマンドが入るはずの場所"),
            "{name}: {said}"
        );
        let conn = kureha::store::open(&case.0.join("store/kureha.db")).unwrap();
        let rows = "SELECT count(*) FROM desk_folder";
        let rows: i64 = conn.query_row(rows, [], |r| r.get(0)).unwrap();
        assert_eq!(rows, 0, "{name}");

        tool(&desk.join("bin"), "from-desk");
        let this = std::env::current_exe().unwrap();
        let args = ["--exact", "in_a_process_of_its_own", "--nocapture"];
        let out = case.run(&this, &args, &path, (TRY, Path::new("1")));
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        let came = said.split_once(CAME).and_then(|(_, a)| a.lines().next());
        if !came.is_some_and(|came| came.starts_with("Ok(") && came.contains("from-desk")) {
            let err = String::from_utf8_lossy(&out.stderr);
            wrong.push(format!("{name}: {said} {err}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
