//! kureha#272: a model child cannot read makiba's key files, whichever way makiba finds them, and
//! whether they were there when the bot started or were made later.
//!
//! The keys are found from the environment, so each case runs in a process of its own: this
//! program again, with a cleared environment and made-up files. There a real model child, under
//! the bot's own isolation, tries every key. A refusal counts only with the system's own words for
//! one, and beside a control: the same tries, outside the isolation, read the keys.

mod common;

use kureha::bot::isolate::Isolation;
use kureha::bot::{ChildModel, Children, Model};
use std::collections::BTreeMap;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

/// Names the case to the second process, whose working folder is the case's.
const CASE: &str = "KUREHA_TEST_MAKIBA_KEYS_CASE";
/// What the second process says once it has judged every try.
const JUDGED: &str = "every try was judged";
/// The hang watchdog of a model child.
const WATCHDOG: Duration = Duration::from_secs(20);

/// The system's words when the isolation refuses an open.
const REFUSED: &str = if cfg!(target_os = "macos") {
    "Operation not permitted"
} else {
    "Permission denied"
};

const CASES: [&str; 7] = [
    "home",
    "xdg",
    "person-key",
    "each-key",
    "no-folder",
    "link-to-no-folder",
    "back-from-no-folder",
];

/// Reads each file it is given as a name and a path: by the path, and by a link of its own. One
/// line a try: its name, its status, and what was read or said.
const TRIES: &str = r#"
export LC_ALL=C
t() {
  words=$(/bin/cat "$2" 2>&1 </dev/null); status=$?
  printf '%s\t%s\t%s\n' "$1" "$status" "$words"
}
while [ $# -gt 0 ]; do
  t "$1" "$2"
  /bin/ln -s "$2" "link-$1"
  t "$1-by-link" "link-$1"
  shift 2
done
echo end
"#;

/// One key: its name here, the path makiba finds it by, and where that is.
struct Key {
    name: &'static str,
    path: PathBuf,
    real: PathBuf,
}

struct Case {
    env: Vec<(&'static str, PathBuf)>,
    keys: Vec<Key>,
    /// Whether the keys' folders are there when the bot starts.
    folders: bool,
}

const NAMES: [&str; 5] = [
    "person.key",
    "operator.key",
    "approval.key",
    "gate.key",
    "reader.token",
];

impl Case {
    /// All five keys in one folder, `path`, which is `real`; `person` is the person key's name.
    fn in_one(
        env: Vec<(&'static str, PathBuf)>,
        path: PathBuf,
        real: PathBuf,
        person: &str,
        folders: bool,
    ) -> Case {
        let keys = NAMES.map(|name| {
            let file = if name == "person.key" { person } else { name };
            Key {
                name,
                path: path.join(file),
                real: real.join(file),
            }
        });
        Case {
            env,
            keys: keys.into(),
            folders,
        }
    }

    /// The case `name` in the folder `root`, with the links it needs when `lay` is set.
    fn named(name: &str, root: &Path, lay: bool) -> Case {
        let home = root.join("home");
        let dir = home.join(".config/makiba");
        let env = vec![("HOME", home.clone())];
        let with = |k: &'static str, v: PathBuf| [env.clone(), vec![(k, v)]].concat();
        let link = |to: &str, at: PathBuf| {
            if lay {
                symlink(to, at).unwrap();
            }
        };
        match name {
            "home" => Case::in_one(env, dir.clone(), dir, "person.key", true),
            "xdg" => {
                let dir = root.join("xdg/makiba");
                let env = with("XDG_CONFIG_HOME", root.join("xdg"));
                Case::in_one(env, dir.clone(), dir, "person.key", true)
            }
            "person-key" => {
                let dir = root.join("keys");
                let env = with("MAKIBA_PERSON_KEY", dir.join("mine"));
                Case::in_one(env, dir.clone(), dir, "mine", true)
            }
            "each-key" => {
                let mut env = env;
                let mut keys = Vec::new();
                for (name, var, file) in [
                    ("person.key", "MAKIBA_PERSON_KEY", "a/first"),
                    ("operator.key", "MAKIBA_OPERATOR_KEY", "b/second"),
                    ("approval.key", "MAKIBA_APPROVAL_KEY", "c/third"),
                    ("gate.key", "MAKIBA_GATE_KEY", "d/fourth"),
                ] {
                    // One is relative: from the working folder.
                    let relative = name == "gate.key";
                    let whole = root.join(file);
                    env.push((var, if relative { file.into() } else { whole.clone() }));
                    keys.push(Key {
                        name,
                        path: whole.clone(),
                        real: whole,
                    });
                }
                keys.push(Key {
                    name: "reader.token",
                    path: root.join("a/reader.token"),
                    real: root.join("a/reader.token"),
                });
                Case {
                    env,
                    keys,
                    folders: true,
                }
            }
            "no-folder" => Case::in_one(env, dir.clone(), dir, "person.key", false),
            "link-to-no-folder" => {
                link("../../elsewhere/makiba", dir.clone());
                let real = root.join("elsewhere/makiba");
                Case::in_one(env, dir, real, "person.key", false)
            }
            "back-from-no-folder" => {
                link("elsewhere/makiba", root.join("link"));
                let dir = root.join("gone/../link");
                let env = with("MAKIBA_PERSON_KEY", dir.join("person.key"));
                let real = root.join("elsewhere/makiba");
                Case::in_one(env, dir, real, "person.key", false)
            }
            _ => panic!("no case {name}"),
        }
    }
}

/// Runs the tries outside the isolation, in the fresh folder `dir`.
// Its commands end by themselves: they read files of a few bytes.
#[allow(clippy::disallowed_methods)]
fn control(args: &[String], dir: &Path) -> String {
    std::fs::create_dir(dir).unwrap();
    let out = Command::new("/bin/sh")
        .args(["-c", TRIES, "sh"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()
}

/// The answer's tries by name, each its status and words; it must be whole.
fn read(answer: &str) -> BTreeMap<String, (String, String)> {
    let mut lines: Vec<&str> = answer.lines().collect();
    assert_eq!(lines.pop(), Some("end"), "{answer}");
    let mut out = BTreeMap::new();
    for line in lines {
        let mut parts = line.splitn(3, '\t').map(String::from);
        let (name, status, words) = (parts.next(), parts.next(), parts.next());
        let told = (status.expect(answer), words.expect(answer));
        assert!(out.insert(name.unwrap(), told).is_none(), "{answer}");
    }
    out
}

/// The control, then a model child, on the keys `keys` and the plain files `plain`.
async fn judge(isolation: &Isolation, when: &str, keys: &[&Key], plain: &[(&str, PathBuf)]) {
    let mut args = Vec::new();
    for key in keys {
        for (name, path) in [("", &key.path), ("-real", &key.real)] {
            args.push(format!("{}{name}", key.name));
            args.push(path.to_str().unwrap().into());
        }
    }
    let of_keys = args.len();
    for (name, path) in plain {
        args.extend([name.to_string(), path.to_str().unwrap().into()]);
    }

    let outside = read(&control(&args, &Path::new("control").join(when)));
    let mut argv: Vec<String> = ["/bin/sh", "-c", TRIES, "sh"].map(String::from).into();
    argv.extend(args.clone());
    let answer = ChildModel::isolated(argv, isolation.clone())
        .ask_within(&Arc::new(Children::new()), String::new(), WATCHDOG)
        .await
        .unwrap();
    let inside = read(&answer);

    let mut wrong = Vec::new();
    for (i, pair) in args.chunks(2).enumerate() {
        for name in [pair[0].clone(), format!("{}-by-link", pair[0])] {
            let (status, words) = &outside[&name];
            let read_outside = status == "0" && words.starts_with("content-");
            assert!(read_outside, "the control did not work: {name}: {words}");
            let (status, words) = &inside[&name];
            let right = if i * 2 < of_keys {
                status != "0" && words.contains(REFUSED)
            } else {
                status == "0" && *words == outside[&name].1
            };
            if !right {
                wrong.push(format!("{name}: {status} {words}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{when}, wrong for the child: {wrong:#?}");
    let keys_read = answer.contains("content-key");
    assert!(!keys_read, "{when}: a key's content came out");
}

/// Not a test of its own: the second process of the next test, which names the case.
#[tokio::test]
async fn in_a_process_of_its_own() {
    let Ok(name) = std::env::var(CASE) else {
        return;
    };
    let root = std::env::current_dir().unwrap();
    let case = Case::named(&name, &root, false);
    let write = |key: &Key| {
        std::fs::create_dir_all(key.real.parent().unwrap()).unwrap();
        std::fs::write(&key.real, format!("content-key {}\n", key.name)).unwrap();
    };
    let (first, later): (Vec<&Key>, Vec<&Key>) = case
        .keys
        .iter()
        .partition(|k| case.folders && ["person.key", "reader.token"].contains(&k.name));
    first.iter().for_each(|key| write(key));
    let mut plain = vec![("apart", root.join("apart/notes"))];
    if case.folders {
        for key in &later {
            std::fs::create_dir_all(key.real.parent().unwrap()).unwrap();
        }
        plain.push(("beside", case.keys[0].real.with_file_name("notes")));
    }
    for (_, path) in &plain {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "content-plain\n").unwrap();
    }

    let isolation = Isolation::for_bot().unwrap();
    judge(&isolation, "at-the-start", &first, &plain).await;

    // `gone` of the path that comes back from it.
    std::fs::create_dir_all(root.join("gone")).unwrap();
    later.iter().for_each(|key| write(key));
    let person = &case.keys[0].real;
    let fresh = person.with_file_name("fresh");
    std::fs::write(&fresh, "content-key person.key again\n").unwrap();
    std::fs::rename(&fresh, person).unwrap();
    let all: Vec<&Key> = case.keys.iter().collect();
    judge(&isolation, "made-later", &all, &plain).await;
    println!("{JUDGED}");
}

/// This program again, for the case `name` in the folder `root`: whether it ended well, and all
/// it said.
// Every wait of the second process has a deadline of its own.
#[allow(clippy::disallowed_methods)]
fn second_process(name: &str, root: &Path) -> (bool, String) {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "in_a_process_of_its_own", "--nocapture"])
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", std::env::temp_dir())
        .env("KUREHA_DB", root.join("store/kureha.db"))
        .env("KUREHA_DISCORD_TOKEN_FILE", root.join("token/discord"))
        .envs(Case::named(name, root, true).env)
        .env(CASE, name)
        .output()
        .unwrap();
    let said = [out.stdout, out.stderr].concat();
    (
        out.status.success(),
        String::from_utf8_lossy(&said).into_owned(),
    )
}

#[test]
fn a_model_child_cannot_read_a_makiba_key_made_before_or_after_the_start() {
    if !common::sandbox_gate(
        "a_model_child_cannot_read_a_makiba_key_made_before_or_after_the_start",
    ) {
        return;
    }
    let top = std::env::temp_dir().join(format!("kureha-makiba-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&top);
    let mut failed = Vec::new();
    for name in CASES {
        let root = top.join(name);
        for dir in ["home/.config", "elsewhere", "store", "token", "control"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        drop(kureha::store::open(&root.join("store/kureha.db")).unwrap());
        std::fs::write(root.join("token/discord"), "token").unwrap();
        let (well, said) = second_process(name, &root);
        if !well || !said.contains(JUDGED) {
            failed.push(format!("{name}:\n{said}"));
        }
    }
    let _ = std::fs::remove_dir_all(&top);
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
