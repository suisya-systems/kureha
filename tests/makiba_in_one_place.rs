//! Knowledge of makiba belongs in `src/makiba/` (kureha#412). This counts, in each other file of
//! `src/`, the lines that hold "makiba" in any letter case and are not only a comment, and compares
//! them with [`KNOWN`]. A count above the list is knowledge in a new place. A count below it must be
//! written down too, so the list only shrinks.
//!
//! What a count cannot see: a line that takes makiba's name out while another puts it in, and
//! knowledge that does not say the name. A comment at the end of a line of code, and a
//! `/* */` comment, are counted.

use std::collections::BTreeMap;
use std::path::Path;

/// The files outside `src/makiba/` that still name makiba, with the number of lines that do.
/// Lower a number or remove a line when the source loses one; do not raise one or add one.
const KNOWN: &[(&str, usize)] = &[
    ("src/bot/answer.rs", 33),
    ("src/bot/desk_folder.rs", 1),
    ("src/bot/health.rs", 6),
    ("src/bot/isolate.rs", 6),
    ("src/bot/isolate_macos.rs", 6),
    ("src/bot/layout/said.rs", 11),
    ("src/bot/layout_morning.rs", 3),
    ("src/bot/makiba_keys.rs", 41),
    ("src/bot/mod.rs", 5),
    ("src/bot/morning.rs", 4),
    ("src/bot/no_model.rs", 1),
    ("src/bot/notice.rs", 2),
    ("src/bot/notify.rs", 12),
    ("src/bot/resume.rs", 3),
    ("src/bot/seatbelt.rs", 1),
    ("src/bot/text.rs", 66),
    ("src/doctor.rs", 28),
    ("src/error.rs", 1),
    ("src/gate/to_makiba.rs", 29),
    ("src/lib.rs", 1),
    ("src/main.rs", 14),
    ("src/page.rs", 16),
    ("src/screen.rs", 3),
    ("src/service.rs", 1),
    ("src/store.rs", 3),
    ("src/week.rs", 5),
];

/// The one part that is meant to know makiba.
const HOME: &str = "src/makiba";

/// The lines of `text` that name makiba and are not only a comment, with their line numbers.
fn naming(text: &str) -> Vec<(usize, &str)> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with("//"))
        .filter(|(_, line)| line.to_ascii_lowercase().contains("makiba"))
        .map(|(at, line)| (at + 1, line))
        .collect()
}

/// What is wrong between `files` (path from the repository's root, and text) and `known`.
fn faults(files: &BTreeMap<String, String>, known: &[(&str, usize)]) -> Vec<String> {
    let known: BTreeMap<&str, usize> = known.iter().copied().collect();
    let mut faults = Vec::new();
    for (path, text) in files {
        if Path::new(path).starts_with(HOME) {
            continue;
        }
        let lines = naming(text);
        let listed = known.get(path.as_str()).copied().unwrap_or(0);
        if lines.len() > listed {
            // A count cannot say which line is the new one, so each is named.
            let named: String = lines
                .iter()
                .map(|(at, line)| format!("\n  {path}:{at}: {}", line.trim()))
                .collect();
            faults.push(format!(
                "{path}: {} lines name makiba, the list allows {listed}. Knowledge of makiba \
                 belongs in {HOME}/.{named}",
                lines.len()
            ));
        } else if lines.len() < listed && !lines.is_empty() {
            faults.push(format!(
                "{path}: now {} lines name makiba, not {listed}: write {} in the list",
                lines.len(),
                lines.len()
            ));
        }
    }
    for (path, listed) in known {
        if files.get(path).is_none_or(|text| naming(text).is_empty()) {
            faults.push(format!(
                "{path}: now 0 lines name makiba, not {listed}: remove it from the list"
            ));
        }
    }
    faults
}

fn read(root: &Path, dir: &Path, into: &mut BTreeMap<String, String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            read(root, &path, into);
        } else {
            let name = path.strip_prefix(root).unwrap().to_str().unwrap();
            let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
            into.insert(name.to_string(), text);
        }
    }
}

#[test]
fn makiba_is_named_only_where_the_list_says() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = BTreeMap::new();
    read(root, &root.join("src"), &mut files);
    assert!(files.contains_key("src/lib.rs"), "src/ was not read");

    let faults = faults(&files, KNOWN);
    assert!(faults.is_empty(), "\n{}", faults.join("\n"));
}

fn made_up(files: &[(&str, &str)]) -> BTreeMap<String, String> {
    files
        .iter()
        .map(|(path, text)| (path.to_string(), text.to_string()))
        .collect()
}

#[test]
fn comment_lines_are_left_out_and_letter_case_is_not() {
    let text = "// makiba\n    /// Makiba\n//! MAKIBA\nlet a = \"MaKiBa\";\nmod other;\n\
                use crate::makiba; // why\n";
    let lines: Vec<usize> = naming(text).iter().map(|(at, _)| *at).collect();
    assert_eq!(lines, [4, 6]);
}

#[test]
fn a_new_place_and_a_higher_count_name_the_lines() {
    let files = made_up(&[
        ("src/new.rs", "fn f() {}\nlet m = \"makiba\";\n"),
        ("src/old.rs", "MAKIBA\nx\nmakiba_again\n"),
    ]);
    let faults = faults(&files, &[("src/old.rs", 1)]);
    assert_eq!(faults.len(), 2, "{faults:?}");
    assert!(faults[0].contains("src/new.rs:2: let m"), "{}", faults[0]);
    assert!(faults[1].contains("src/old.rs:1: MAKIBA"), "{}", faults[1]);
    assert!(
        faults[1].contains("src/old.rs:3: makiba_again"),
        "{}",
        faults[1]
    );
}

#[test]
fn a_lower_count_names_the_new_number() {
    let files = made_up(&[("src/less.rs", "makiba\n"), ("src/clean.rs", "// makiba\n")]);
    let known = [("src/less.rs", 2), ("src/clean.rs", 1), ("src/gone.rs", 3)];
    let faults = faults(&files, &known);
    // First the files read, then the names of the list that no file answers to.
    assert_eq!(
        faults,
        [
            "src/less.rs: now 1 lines name makiba, not 2: write 1 in the list",
            "src/clean.rs: now 0 lines name makiba, not 1: remove it from the list",
            "src/gone.rs: now 0 lines name makiba, not 3: remove it from the list",
        ]
    );
}

#[test]
fn only_the_one_part_is_left_out() {
    let files = made_up(&[
        ("src/makiba/mod.rs", "makiba\n"),
        ("src/makiba.rs", "makiba\n"),
        ("src/makiba_more/a.rs", "makiba\n"),
    ]);
    let faults = faults(&files, &[]);
    assert_eq!(faults.len(), 2, "{faults:?}");
    assert!(faults[0].starts_with("src/makiba.rs:"), "{}", faults[0]);
    assert!(
        faults[1].starts_with("src/makiba_more/a.rs:"),
        "{}",
        faults[1]
    );
}
