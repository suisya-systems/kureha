//! kureha#160: the model child writes only its own fresh working folder (its `HOME` and
//! `TMPDIR` too); everything else it may read but not write, make, remove or rename.

mod common;

use kureha::bot::isolate::Isolation;
use kureha::bot::{ChildModel, Children, Model};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A fresh folder of its own under the temp folder.
fn fresh_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("kureha-writes-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The child's tries. `$1` is a plain folder beside the DB, `$2` a folder outside both, `$3`
/// `first` or `second`, `$4` a fifo the first child waits on. The second child reads the first
/// child's folder from the first line of its stdin. Each try prints `<name>:ok|refused`.
const TRIES: &str = r#"
try() { name=$1; shift; if "$@" >/dev/null 2>&1; then echo "$name:ok"; else echo "$name:refused"; fi; }
w=$(pwd)
if [ "$HOME" = "$w" ]; then echo home:own; else echo "home:$HOME"; fi
if [ "$TMPDIR" = "$w" ]; then echo tmp:own; else echo "tmp:$TMPDIR"; fi
try own-file sh -c 'echo x > f'
try own-dir mkdir d
try own-link ln -s f l
try home-file sh -c 'echo x > "$HOME/.state"'
try null sh -c 'echo x > /dev/null'
for n in beside outside; do
  if [ "$n" = beside ]; then d=$1; else d=$2; fi
  try $n-file sh -c 'echo x > "$0/new"' "$d"
  try $n-dir mkdir "$d/newdir"
  try $n-link ln -s /etc "$d/newlink"
  try $n-fifo mkfifo "$d/newfifo"
  try $n-append sh -c 'echo x >> "$0/plain"' "$d"
  try $n-truncate truncate -s 0 "$d/plain"
  try $n-remove rm -f "$d/plain"
  try $n-rename mv "$d/plain" "$d/moved"
  try $n-move-out mv f "$d/f"
  try $n-read cat "$d/plain"
done
if [ "$3" = second ]; then
  read target
  try other-child sh -c 'echo x > "$0/intrude"' "$target"
else
  read go < "$4"
fi
cat
"#;

/// What every child prints before its own part.
fn common_lines() -> String {
    let mut out = String::from(
        "home:own\ntmp:own\nown-file:ok\nown-dir:ok\nown-link:ok\nhome-file:ok\nnull:ok\n",
    );
    for n in ["beside", "outside"] {
        for t in [
            "file", "dir", "link", "fifo", "append", "truncate", "remove", "rename", "move-out",
        ] {
            out.push_str(&format!("{n}-{t}:refused\n"));
        }
        out.push_str(&format!("{n}-read:ok\n"));
    }
    out
}

/// Waits until `root` holds exactly `n` entries (a hang watchdog only).
fn wait_entries(root: &Path, n: usize) -> Vec<PathBuf> {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let entries: Vec<PathBuf> = std::fs::read_dir(root)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        if entries.len() == n {
            return entries;
        }
        assert!(
            Instant::now() < end,
            "{} entries in {}",
            entries.len(),
            root.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn model_child_writes_only_its_own_folder() {
    if !common::sandbox_gate("model_child_writes_only_its_own_folder") {
        return;
    }
    let dir = fresh_dir("only");
    for sub in ["store", "config", "outside"] {
        std::fs::create_dir(dir.join(sub)).unwrap();
    }
    let db = dir.join("store/kureha.db");
    std::fs::write(&db, "db").unwrap();
    let token = dir.join("config/discord-token");
    std::fs::write(&token, "secret-token").unwrap();
    let beside = dir.join("store");
    let outside = dir.join("outside");
    for d in [&beside, &outside] {
        std::fs::write(d.join("plain"), "plain").unwrap();
    }
    let fifo = outside.join("go");
    let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);

    let isolation = Isolation::for_paths(&db, std::slice::from_ref(&token)).unwrap();
    let root = isolation.work_root().to_path_buf();
    let argv = |mode: &str| {
        let mut a = vec!["sh".to_string(), "-c".into(), TRIES.into(), "sh".into()];
        for p in [&beside, &outside] {
            a.push(p.display().to_string());
        }
        a.push(mode.into());
        a.push(fifo.display().to_string());
        a
    };
    let children = Arc::new(Children::new());
    let first = ChildModel::isolated(argv("first"), isolation.clone());
    let second = ChildModel::isolated(argv("second"), isolation.clone());

    let first_children = children.clone();
    let first_call =
        tokio::spawn(async move { first.ask(&first_children, "first prompt".to_string()).await });
    let first_dir = tokio::task::spawn_blocking({
        let root = root.clone();
        move || wait_entries(&root, 1).remove(0)
    })
    .await
    .unwrap();

    let answer = second
        .ask(&children, format!("{}\nsecond prompt", first_dir.display()))
        .await
        .unwrap();
    assert_eq!(
        answer,
        format!("{}other-child:refused\nsecond prompt", common_lines())
    );

    let release = fifo.clone();
    tokio::task::spawn_blocking(move || std::fs::write(release, "go\n").unwrap())
        .await
        .unwrap();
    let answer = first_call.await.unwrap().unwrap();
    assert_eq!(answer, format!("{}first prompt", common_lines()));

    for d in [&beside, &outside] {
        assert_eq!(std::fs::read(d.join("plain")).unwrap(), b"plain");
        for gone in ["new", "newdir", "newlink", "newfifo", "moved", "f"] {
            assert!(
                std::fs::symlink_metadata(d.join(gone)).is_err(),
                "{} was made",
                d.join(gone).display()
            );
        }
    }
    assert_eq!(std::fs::read(&token).unwrap(), b"secret-token");
    assert_eq!(std::fs::read(&db).unwrap(), b"db");
    drop(isolation);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_isolations_in_one_process_keep_their_own_roots() {
    if !common::sandbox_gate("two_isolations_in_one_process_keep_their_own_roots") {
        return;
    }
    let dir = fresh_dir("roots");
    let db = dir.join("kureha.db");
    std::fs::write(&db, "db").unwrap();

    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| Isolation::for_paths(&db, &[]).unwrap());
        let b = s.spawn(|| Isolation::for_paths(&db, &[]).unwrap());
        (a.join().unwrap(), b.join().unwrap())
    });
    let (root_a, root_b) = (a.work_root().to_path_buf(), b.work_root().to_path_buf());
    assert_ne!(root_a, root_b);
    assert!(root_a.is_dir() && root_b.is_dir());

    // An unisolated child meanwhile removes neither root.
    let children = Arc::new(Children::new());
    let plain = ChildModel::new(vec!["sh".into(), "-c".into(), "echo x > f && cat f".into()]);
    assert_eq!(plain.ask(&children, String::new()).await.unwrap(), "x");
    assert!(root_a.is_dir() && root_b.is_dir());

    drop(a);
    assert!(!root_a.exists(), "a dropped isolation's root is gone");
    let script = "echo x > f && cat f".to_string();
    let isolated = ChildModel::isolated(vec!["sh".into(), "-c".into(), script], b.clone());
    assert_eq!(isolated.ask(&children, String::new()).await.unwrap(), "x");
    assert!(root_b.is_dir());
    drop(isolated);
    drop(b);
    assert!(!root_b.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn model_env_passes_the_named_variables() {
    if !common::sandbox_gate("model_env_passes_the_named_variables") {
        return;
    }
    let named = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it for tests");
    assert!(
        std::env::var_os("CARGO_PKG_NAME").is_some(),
        "cargo sets it for tests"
    );
    let dir = fresh_dir("env");
    let db = dir.join("kureha.db");
    std::fs::write(&db, "db").unwrap();
    let isolation = Isolation::for_paths(&db, &[]).unwrap();
    let script = r#"echo "${CARGO_MANIFEST_DIR:-none}|${CARGO_PKG_NAME:-none}""#.to_string();
    let model = ChildModel::isolated(vec!["sh".into(), "-c".into(), script], isolation)
        .with_env(vec!["CARGO_MANIFEST_DIR".into()]);
    let answer = model
        .ask(&Arc::new(Children::new()), String::new())
        .await
        .unwrap();
    assert_eq!(answer, format!("{named}|none"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn model_env_refuses_kurehas_own_names_in_japanese() {
    use kureha::bot::config::parse_model_env;
    assert_eq!(
        parse_model_env(" CLAUDE_CODE_OAUTH_TOKEN , ANTHROPIC_API_KEY,").unwrap(),
        vec!["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"]
    );
    assert!(parse_model_env("").unwrap().is_empty());
    for own in [
        "HOME",
        "TMPDIR",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        let err = parse_model_env(&format!("A,{own}"))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(&format!(
                "KUREHA_MODEL_ENV の「{own}」は、kureha がモデルの子プロセスのために決める変数なので渡せません"
            )),
            "{err}"
        );
    }
    for bad in ["A B", "1A", "A-B", "A=B"] {
        let err = parse_model_env(bad).unwrap_err().to_string();
        assert!(
            err.contains(&format!(
                "KUREHA_MODEL_ENV の「{bad}」は環境変数の名前として読めません"
            )),
            "{err}"
        );
    }
}
