//! kureha#458: the edges of the release's archive that the review of it found.
//! `tests/release_pack.rs` holds what the archive is.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Folder {
    fn new(name: &str) -> Folder {
        let root =
            std::env::temp_dir().join(format!("kureha-458-edges-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Folder(root)
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

fn scripts() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts")
}

/// Whether the command ended well, and all it said.
fn run(command: &mut Command) -> (bool, String) {
    // The scripts end by themselves.
    #[allow(clippy::disallowed_methods)]
    let out = command.output().unwrap();
    let said = [out.stdout, out.stderr].concat();
    (
        out.status.success(),
        String::from_utf8_lossy(&said).into_owned(),
    )
}

/// Makes a project with one library, which holds `file` beside its source.
fn project(folder: &Folder, file: &str) {
    let script = std::fs::read_to_string(scripts().join("release-pack.sh")).unwrap();
    folder.write("project/scripts/release-pack.sh", &script);
    folder.write("project/LICENSE", "The licence of the project.\n");
    folder.write("project/src/main.rs", "fn main() {}\n");
    folder.write(
        "project/Cargo.toml",
        "[package]\nname = \"madeup\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n\n\
         [dependencies]\nlibrary = { path = \"../library\" }\n",
    );
    folder.write(
        "project/Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"library\"\nversion = \"1.2.3\"\n\n\
         [[package]]\nname = \"madeup\"\nversion = \"0.1.0\"\ndependencies = [\n \"library\",\n]\n",
    );
    let _ = std::fs::remove_dir_all(folder.0.join("library"));
    folder.write(
        "library/Cargo.toml",
        "[package]\nname = \"library\"\nversion = \"1.2.3\"\nedition = \"2024\"\n",
    );
    folder.write("library/src/lib.rs", "");
    folder.write(&format!("library/{file}"), "Some text.\n");
}

/// Packs that project: whether an archive was made, and all the script said.
fn pack(folder: &Folder) -> (bool, String) {
    let (ended_well, said) = run(Command::new("/bin/sh")
        .arg(folder.0.join("project/scripts/release-pack.sh"))
        .arg(folder.0.join("project/LICENSE"))
        .args(["1.2.3", "macos-arm64"])
        .arg(&folder.0));
    let archive = folder.0.join("kureha-1.2.3-macos-arm64.tar.gz");
    assert_eq!(std::fs::remove_file(archive).is_ok(), ended_well, "{said}");
    (ended_well, said)
}

/// A folder of a library that cannot be read may hold the licence of code it carries.
#[test]
fn a_folder_that_cannot_be_read_stops_it() {
    let folder = Folder::new("unread");
    project(&folder, "LICENSE");
    folder.write("library/vendored/LICENSE", "Some text.\n");
    let vendored = folder.0.join("library/vendored");
    let mode = |mode| std::fs::set_permissions(&vendored, Permissions::from_mode(mode)).unwrap();
    mode(0o000);
    let (made, said) = pack(&folder);
    mode(0o755);
    assert!(!made && said.contains("library/vendored"), "{said}");
}

/// A file whose name only begins like that of a licence is none; the usual names all are.
#[test]
fn only_a_licence_file_counts_as_a_licence_text() {
    let folder = Folder::new("names");
    let project = |file: &str| {
        project(&folder, file);
        pack(&folder)
    };
    for file in [
        "licensed.json",
        "license-check.py",
        "license-check",
        "LICENSE-README.md",
        "LICENSE-FAQ.txt",
        "LICENSE-MITIGATION",
        "license.toml",
        "licenser",
        "copyingmachine.txt",
        "COPYRIGHT",
        "NOTICE",
    ] {
        let (made, said) = project(file);
        assert!(!made && said.contains("library 1.2.3"), "{file}: {said}");
    }
    for file in [
        "LICENSE",
        "licence.txt",
        "LICENSE-MIT",
        "LICENSE-APACHE-2.0",
        "LICENSE-Apache-2.0.txt",
        "LICENSE_MIT.md",
        "LICENSE.MIT",
        "LICENSE-BSD-3-Clause",
        "LICENSE-MIT-APACHE",
        "COPYING",
        "COPYING.txt",
        "UNLICENSE",
    ] {
        let (made, said) = project(file);
        assert!(made, "{file}: {said}");
    }
}

/// The command in the profile's comment, with these shell functions in place of what it calls: the
/// profile it wrote, if it wrote one, and all it said.
fn installed(folder: &Folder, stand_ins: &str) -> (Option<String>, String) {
    let profile = std::fs::read_to_string(scripts().join("apparmor-kureha")).unwrap();
    let command: Vec<&str> = profile
        .lines()
        .filter_map(|line| line.strip_prefix("#   "))
        .collect();
    let sudo = "sudo() { [ \"$1\" != tee ] || cat >\"$WRITTEN\"; }";
    let written = folder.0.join("written");
    let (_, said) = run(Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("{sudo}\n{stand_ins}\n{}", command.join("\n")))
        .current_dir(scripts())
        .env("HOME", &folder.0)
        .env("WRITTEN", &written)
        .env("TURNED", folder.0.join("turned")));
    (std::fs::read_to_string(&written).ok(), said)
}

/// The home folder that was checked is the one that is written in the profile, also when a link on
/// its path is turned to another folder meanwhile.
#[test]
fn the_profile_names_the_home_folder_that_was_checked() {
    let folder = Folder::new("turned");
    // Each time it is asked, `pwd` says another folder: first a sound one, then a pattern.
    let (written, said) = installed(
        &folder,
        "pwd() { if [ -e \"$TURNED\" ]; then echo '/home/*'; else : >\"$TURNED\"; echo /home/one; fi; }",
    );
    let written = written.unwrap_or_else(|| panic!("{said}"));
    assert!(
        written.contains("\nprofile kureha /home/one/.local/bin/kureha flags=(unconfined) {\n"),
        "{written}"
    );
}

/// A check of the home folder that could not be made is not one that passed.
#[test]
fn a_check_that_fails_loads_nothing() {
    for (name, broken) in [
        ("tr", "tr() { return 1; }"),
        ("printf", "printf() { return 1; }"),
    ] {
        let folder = Folder::new(name);
        let pattern = "pwd() { echo '/home/*'; }";
        let (written, said) = installed(&folder, &format!("{pattern}\n{broken}"));
        assert_eq!(written, None, "{name}: {said}");
        assert!(said.contains("nothing was loaded\n"), "{name}: {said}");
    }
}
