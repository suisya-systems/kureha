//! kureha#237: the person sets kureha up from the README alone, so it names every setting the
//! program reads. A setting is a `KUREHA_` name that opens a string literal under `src/`.

use std::collections::BTreeSet;
use std::path::Path;

fn names_in(text: &str, opened_by: &str) -> BTreeSet<String> {
    let is_name = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
    let prefix = format!("{opened_by}KUREHA_");
    text.match_indices(&prefix)
        .map(|(at, _)| {
            text[at + opened_by.len()..]
                .chars()
                .take_while(|c| is_name(*c))
                .collect()
        })
        .collect()
}

fn read_settings(dir: &Path, into: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            read_settings(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.extend(names_in(&std::fs::read_to_string(&path).unwrap(), "\""));
        }
    }
}

#[test]
fn every_setting_the_program_reads_is_named_in_the_readme() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut read = BTreeSet::new();
    read_settings(&root.join("src"), &mut read);
    // One read through a variable's literal and one through a constant, so that a search that
    // finds nothing cannot pass.
    for known in ["KUREHA_PERSON_ID", "KUREHA_MAIL_DIR"] {
        assert!(read.contains(known), "the search of src/ missed {known}");
    }
    let readme = std::fs::read_to_string(root.join("README.md")).unwrap();
    let named = names_in(&readme, "");
    let missing: Vec<&String> = read.difference(&named).collect();
    assert!(
        missing.is_empty(),
        "README.md does not name these settings: {missing:?}"
    );
}
