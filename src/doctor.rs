//! `kureha doctor`: every check the bot needs to start, run in one pass, one line each.
//!
//! It never prints the token, never calls Discord and never runs the model (the model check is
//! only "the first word is an executable"). The database check opens (and so creates) the
//! database, as `kureha bot` would at start.

use crate::model_tools::{self, Verdict};
use crate::{Error, bot, screen, store};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// The result of one check.
pub struct Check {
    pub what: &'static str,
    /// What was found (what is in place when it passed, what is wrong when it failed).
    pub found: String,
    /// What to do about it; `None` when the check passed.
    pub todo: Option<String>,
    /// The check passed but could not settle everything it looks at (the line says what).
    pub warn: bool,
}

impl Check {
    pub fn passed(&self) -> bool {
        self.todo.is_none()
    }

    /// `ok   <what>: <found>`, `WARN <what>: <found>` or `FAIL <what>: <found> -- <what to do>`.
    pub fn line(&self) -> String {
        let one = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        match &self.todo {
            None if self.warn => format!("WARN {}: {}", self.what, one(&self.found)),
            None => format!("ok   {}: {}", self.what, one(&self.found)),
            Some(todo) => format!("FAIL {}: {} -- {}", self.what, one(&self.found), one(todo)),
        }
    }
}

fn pass(what: &'static str, found: impl Into<String>) -> Check {
    Check {
        what,
        found: found.into(),
        todo: None,
        warn: false,
    }
}

fn fail(what: &'static str, found: impl Into<String>, todo: impl Into<String>) -> Check {
    Check {
        what,
        found: found.into(),
        todo: Some(todo.into()),
        warn: false,
    }
}

/// Runs every check, in a fixed order, whatever fails before.
pub fn run() -> Vec<Check> {
    vec![person(), model(), token(), makiba(), database()]
}

fn person() -> Check {
    const WHAT: &str = "KUREHA_PERSON_ID";
    match bot::config::person_id() {
        Ok(_) => pass(WHAT, "set"),
        Err(e) => fail(
            WHAT,
            e.to_string(),
            "set it to the person's numeric Discord user id",
        ),
    }
}

fn model() -> Check {
    const WHAT: &str = "KUREHA_MODEL";
    let argv = match bot::config::model_argv() {
        Ok(a) => a,
        Err(e) => {
            return fail(
                WHAT,
                e.to_string(),
                "set it to a JSON array of strings, the model command",
            );
        }
    };
    let Some(p) = find_executable(&argv[0]) else {
        return fail(
            WHAT,
            format!("{} is not an executable", argv[0]),
            "put the first word on PATH or give its full path",
        );
    };
    // The model child's network bound (kureha#155): the same proof `kureha bot` runs at start.
    let hosts = match bot::config::model_api_hosts() {
        Ok(h) => h,
        Err(e) => {
            return fail(
                WHAT,
                e.to_string(),
                "set KUREHA_MODEL_API_HOSTS to host names separated by commas",
            );
        }
    };
    let bound = match bot::netns::Bound::for_bot(hosts) {
        Ok(bound) => bound,
        Err(e) => {
            return fail(
                WHAT,
                e.to_string(),
                if cfg!(target_os = "linux") {
                    "run kureha where unprivileged user namespaces are allowed (`unshare -rn true` must work)"
                } else {
                    "/usr/bin/sandbox-exec と /usr/bin/perl が使える Mac の、サンドボックスの外のターミナルで、もう一度 `kureha doctor` を実行してください"
                },
            );
        }
    };
    let found = format!(
        "{} is executable; its network goes only to {}",
        p.display(),
        bound.hosts().join(", ")
    );
    // Whether the child runs with web fetch, web search and shell tools off (kureha#156): read
    // from the argument list only; the model is not run.
    match model_tools::classify_with(&argv, &bot::config::model_no_tools()) {
        Verdict::Declared { program } => pass(
            WHAT,
            format!(
                "{found}。{program} は KUREHA_MODEL_NO_TOOLS に、ツールを持たないモデルとして宣言されています（kureha は確かめません）"
            ),
        ),
        Verdict::Off { setting } => pass(
            WHAT,
            format!(
                "{found}。モデルの子プロセスのWeb取得・Web検索・シェルのツールは切ってあります({setting})"
            ),
        ),
        Verdict::On { why } => fail(
            WHAT,
            format!(
                "{found}。モデルの子プロセスのWeb取得・Web検索・シェルのツールが切ってありません({why})"
            ),
            "KUREHA_MODEL に --tools \"\" と --strict-mcp-config を足してください",
        ),
        Verdict::CannotTell { why } => Check {
            what: WHAT,
            found: format!(
                "{found}。ツールが切ってあるか判定できません。切ってある、とは言えません({why})。{}",
                if model_tools::is_claude(&argv) {
                    "このままでは kureha bot は起動しません（KUREHA_MODEL_NO_TOOLS は claude には使えません）".to_string()
                } else {
                    format!(
                        "このままでは kureha bot は起動しません。ツールを持たないモデルなら、KUREHA_MODEL_NO_TOOLS に {} と書いてください",
                        argv[0]
                    )
                }
            ),
            todo: None,
            warn: true,
        },
    }
}

fn token() -> Check {
    const WHAT: &str = "Discord token file";
    let path = match bot::config::token_path() {
        Ok(p) => p,
        Err(e) => {
            return fail(WHAT, e.to_string(), "set KUREHA_DISCORD_TOKEN_FILE or HOME");
        }
    };
    // `read_token` errors never hold the token; the token itself is dropped here unprinted.
    match bot::config::read_token(&path) {
        Ok(_) => pass(WHAT, format!("{} is private and not empty", path.display())),
        Err(e) => fail(
            WHAT,
            e.to_string(),
            format!("put the bot token in {} and chmod 600 it", path.display()),
        ),
    }
}

fn makiba() -> Check {
    const WHAT: &str = "makiba on PATH";
    let text = match screen::read_from_makiba() {
        Ok(t) => t,
        Err(e) => return fail(WHAT, e.to_string(), "install makiba and put it on PATH"),
    };
    match screen::read(&text) {
        Ok(_) => pass(
            WHAT,
            format!(
                "`makiba screen model` gives an interface kureha reads ({})",
                screen::INTERFACE
            ),
        ),
        Err(e) => fail(
            WHAT,
            e.to_string(),
            format!(
                "use a makiba whose screen is interface {}",
                screen::INTERFACE
            ),
        ),
    }
}

fn database() -> Check {
    const WHAT: &str = "database";
    let path = match store::db_path() {
        Ok(p) => p,
        Err(e) => {
            return fail(WHAT, e.to_string(), "set KUREHA_DB, XDG_STATE_HOME or HOME");
        }
    };
    let opened = (|| -> Result<(), Error> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut conn = store::open(&path)?;
        // A real write (it needs the journal file too): set `user_version` to its own value.
        let tx = conn.transaction()?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
        Ok(())
    })();
    match opened {
        Ok(()) => pass(WHAT, format!("{} is writable", path.display())),
        Err(e) => fail(
            WHAT,
            format!("{}: {e}", path.display()),
            "make its folder writable, or set KUREHA_DB to a writable path",
        ),
    }
}

/// The file `word` names as a program: a path with a slash as it is, a bare name on `PATH`.
fn find_executable(word: &str) -> Option<PathBuf> {
    let is_exec = |p: &Path| {
        let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else {
            return false;
        };
        std::fs::metadata(p).is_ok_and(|m| m.is_file())
            // SAFETY: `c` is a valid NUL-terminated path for the call.
            && unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0
    };
    if word.contains('/') {
        let p = PathBuf::from(word);
        return is_exec(&p).then_some(p);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(word))
        .find(|p| is_exec(p))
}
