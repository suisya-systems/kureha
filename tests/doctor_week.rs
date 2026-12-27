//! kureha#235: `kureha doctor` names every setting without which no model call or no mail would
//! work. makiba and the model are stand-ins; the model is never run and no mail is read.

mod common;

use kureha::doctor;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const PRICES: &str = r#"{"m1":{"currency":"USD","per_call":"0.02"}}"#;
const SECRET: &str = "value-that-is-never-printed";

/// How a line begins that lacks only what the shell was not given. macOS always has a `service`
/// line, which decides there (kureha#251); these homes have none elsewhere.
const UNSET: &str = if cfg!(target_os = "macos") {
    "WARN "
} else {
    "FAIL "
};

/// A scratch folder with `makiba` and a model stand-in (which leaves a mark when run), a token
/// and a Maildir folder whose one message nobody may read.
struct World(PathBuf);

impl World {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("kureha-week-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let w = World(dir);
        w.file(
            "bin/makiba",
            "#!/bin/sh\necho '{\"interface\": 3, \"model\": {}}'\n",
            0o755,
        );
        let ran = w.path("model-ran");
        w.file(
            "bin/wrapper",
            &format!("#!/bin/sh\n: > '{}'\n", ran.display()),
            0o755,
        );
        w.file("token", "tok\n", 0o600);
        std::fs::create_dir_all(w.path("mail/new")).unwrap();
        w.file("mail/cur/1", "Subject: s\n\nbody\n", 0o000);
        w
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn file(&self, name: &str, content: &str, mode: u32) {
        let p = self.path(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, content).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Every setting a first week needs.
    fn settings(&self) -> Vec<(String, String)> {
        let mail = self.path("mail").display().to_string();
        let token = self.path("token").display().to_string();
        let db = self.path("state/kureha.db").display().to_string();
        let path = format!("{}:/usr/bin:/bin", self.path("bin").display());
        [
            ("PATH", path.as_str()),
            ("KUREHA_DB", &db),
            ("KUREHA_DISCORD_TOKEN_FILE", &token),
            ("KUREHA_PERSON_ID", "42"),
            ("KUREHA_MODEL", r#"["wrapper"]"#),
            ("KUREHA_MODEL_NO_TOOLS", "wrapper"),
            ("KUREHA_MONEY_CURRENCY", "USD"),
            ("KUREHA_MONEY_CAP_DAY", "1.00"),
            ("KUREHA_MONEY_CAP_MONTH", "20.00"),
            ("KUREHA_MODEL_NAME", "m1"),
            ("KUREHA_MODEL_PRICES", PRICES),
            ("KUREHA_MAIL_DIR", &mail),
            ("KUREHA_MAIL_SELF", "me@example.com"),
        ]
        .map(|(n, v)| (n.to_string(), v.to_string()))
        .to_vec()
    }

    /// The settings with `changes` over them: `None` takes a setting out.
    fn changed(&self, changes: &[(&str, Option<&str>)]) -> Vec<(String, String)> {
        let mut vars = self.settings();
        for (name, value) in changes {
            vars.retain(|(n, _)| n != name);
            if let Some(value) = value {
                vars.push((name.to_string(), value.to_string()));
            }
        }
        vars
    }

    /// `kureha doctor` with those settings and nothing else: what it printed, and whether it
    /// exited zero.
    fn doctor(&self, changes: &[(&str, Option<&str>)]) -> (String, bool) {
        // A test fixture: it runs the built kureha binary, not product code (kureha#63).
        #[allow(clippy::disallowed_methods)]
        let out = Command::new(env!("CARGO_BIN_EXE_kureha"))
            .arg("doctor")
            .env_clear()
            .env("HOME", &self.0)
            .envs(self.changed(changes))
            .output()
            .unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            out.status.success(),
        )
    }

    /// The `service` line for a settings file of those settings.
    fn service(&self, changes: &[(&str, Option<&str>)]) -> String {
        let env: String = self
            .changed(changes)
            .iter()
            .map(|(n, v)| format!("{n}='{v}'\n"))
            .collect();
        let file = self.path("env");
        std::fs::write(&file, env).unwrap();
        doctor::service(Some(self.0.clone().into()), Path::new(&file)).line()
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The line of the check `what`.
fn line<'a>(out: &'a str, what: &str) -> &'a str {
    out.lines()
        .find(|l| l[5.min(l.len())..].starts_with(&format!("{what}:")))
        .unwrap_or_else(|| panic!("no {what} line: {out}"))
}

#[test]
fn a_missing_money_setting_is_named_as_refusing_every_model_call() {
    let w = World::new("money");
    let refused = |begins: &str, changes: &[(&str, Option<&str>)], says: &[&str]| {
        let (out, ok) = w.doctor(changes);
        let money = line(&out, "money settings");
        assert!(money.starts_with(begins), "{out}");
        assert!(money.contains("モデルは一度も呼ばれません"), "{out}");
        for word in says {
            assert!(money.contains(word), "{word}: {out}");
        }
        assert!(!ok, "{out}");
    };
    for name in [
        "KUREHA_MONEY_CURRENCY",
        "KUREHA_MONEY_CAP_DAY",
        "KUREHA_MONEY_CAP_MONTH",
        "KUREHA_MODEL_NAME",
        "KUREHA_MODEL_PRICES",
    ] {
        refused(UNSET, &[(name, None)], &[name, &format!("{name}=")]);
    }
    refused(
        "FAIL ",
        &[("KUREHA_MONEY_CAP_DAY", Some("five"))],
        &["KUREHA_MONEY_CAP_DAY"],
    );
    refused(
        "FAIL ",
        &[("KUREHA_MODEL_PRICES", Some("{"))],
        &["KUREHA_MODEL_PRICES"],
    );
    refused("FAIL ", &[("KUREHA_MODEL_NAME", Some("m2"))], &["m2"]);
    refused(
        "FAIL ",
        &[("KUREHA_MONEY_CURRENCY", Some("JPY"))],
        &["USD", "JPY"],
    );
    // All that is missing is named in one run.
    refused(
        UNSET,
        &[("KUREHA_MONEY_CURRENCY", None), ("KUREHA_MODEL_NAME", None)],
        &["KUREHA_MONEY_CURRENCY", "KUREHA_MODEL_NAME"],
    );
    let (out, _) = w.doctor(&[]);
    assert!(line(&out, "money settings").starts_with("ok "), "{out}");
    assert!(!w.path("model-ran").exists());
}

#[test]
fn a_mail_setting_under_which_nothing_is_read_or_judged_is_named() {
    let w = World::new("mail");
    let (out, _) = w.doctor(&[("KUREHA_MAIL_DIR", None)]);
    let mail = line(&out, "mail");
    assert!(mail.starts_with("ok "), "{out}");
    assert!(mail.contains("KUREHA_MAIL_DIR"), "{out}");

    let gone = w.path("no-such-folder").display().to_string();
    let both = format!("{},{gone}", w.path("mail").display());
    let (out, ok) = w.doctor(&[("KUREHA_MAIL_DIR", Some(&both))]);
    let mail = line(&out, "mail");
    assert!(mail.starts_with("FAIL ") && mail.contains(&gone), "{out}");
    assert!(!ok, "{out}");

    for (begins, own) in [(UNSET, None), ("FAIL ", Some(" , "))] {
        let (out, ok) = w.doctor(&[("KUREHA_MAIL_SELF", own)]);
        let mail = line(&out, "mail");
        assert!(mail.starts_with(begins), "{out}");
        assert!(mail.contains("KUREHA_MAIL_SELF"), "{out}");
        assert!(!ok, "{out}");
    }

    // The one message cannot be opened: the line is `ok`, so no message was read.
    let (out, _) = w.doctor(&[]);
    let mail = line(&out, "mail");
    assert!(
        mail.starts_with("ok ") && mail.contains("つないでいます。"),
        "{out}"
    );
}

#[test]
fn a_variable_the_model_is_to_be_given_and_is_not_set_is_named() {
    let w = World::new("env");
    let names = (
        "KUREHA_MODEL_ENV",
        Some("KUREHA_TEST_SET,KUREHA_TEST_UNSET"),
    );
    let set = ("KUREHA_TEST_SET", Some(SECRET));
    let (out, ok) = w.doctor(&[names, set]);
    let env = line(&out, "KUREHA_MODEL_ENV");
    assert!(env.starts_with(UNSET), "{out}");
    assert!(env.contains("KUREHA_TEST_UNSET"), "{out}");
    assert!(!env.contains("KUREHA_TEST_SET"), "{out}");
    assert!(!out.contains(SECRET), "{out}");
    assert!(!ok, "{out}");

    let (out, _) = w.doctor(&[names, set, ("KUREHA_TEST_UNSET", Some(SECRET))]);
    assert!(line(&out, "KUREHA_MODEL_ENV").starts_with("ok "), "{out}");
    assert!(!out.contains(SECRET), "{out}");

    // A value written where a name belongs is not repeated.
    let (out, ok) = w.doctor(&[("KUREHA_MODEL_ENV", Some(SECRET))]);
    assert!(line(&out, "KUREHA_MODEL_ENV").starts_with("FAIL "), "{out}");
    assert!(!out.contains(SECRET), "{out}");
    assert!(!ok, "{out}");
}

#[test]
fn the_service_line_checks_the_same_names_in_the_settings_file() {
    let w = World::new("service");
    let got = w.service(&[]);
    assert!(got.starts_with("ok   service:"), "{got}");
    let got = w.service(&[("KUREHA_MAIL_DIR", None)]);
    assert!(got.starts_with("ok   service:"), "{got}");
    assert!(got.contains("KUREHA_MAIL_DIR"), "{got}");
    let got = w.service(&[
        ("KUREHA_MONEY_CAP_MONTH", None),
        ("KUREHA_MAIL_SELF", None),
        ("KUREHA_MODEL_ENV", Some("KUREHA_TEST_UNSET")),
    ]);
    assert!(got.starts_with("FAIL service:"), "{got}");
    for name in [
        "KUREHA_MONEY_CAP_MONTH",
        "KUREHA_MAIL_SELF",
        "KUREHA_TEST_UNSET",
    ] {
        assert!(got.contains(name), "{name}: {got}");
    }
}

#[test]
fn everything_a_first_week_needs_exits_zero() {
    if !common::namespace_gate("everything_a_first_week_needs_exits_zero") {
        return;
    }
    let w = World::new("all");
    let (out, ok) = w.doctor(&[]);
    assert!(ok, "{out}");
    let (out, ok) = w.doctor(&[("KUREHA_MAIL_DIR", None)]);
    assert!(ok, "{out}");
    assert!(!w.path("model-ran").exists());
}
