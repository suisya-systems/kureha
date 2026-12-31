//! kureha#458: `scripts/release-pack.sh` makes the archive a release hands out: the executable, its
//! licence, the licences of every library built into it for that system and of Rust's own library,
//! and for Linux the AppArmor profile. A library with no licence text stops it, by name.
//!
//! Most of it runs on a made-up project whose libraries are folders beside it, so that what must be
//! in the licence file, and what must not, is known. The script reads the project it lies in.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const PROFILE: &str = "scripts/apparmor-kureha";

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn repository() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Whether the command ended well, and all it said.
fn run(command: &mut Command) -> (bool, String) {
    // The script and tar end by themselves.
    #[allow(clippy::disallowed_methods)]
    let out = command.output().unwrap();
    let said = [out.stdout, out.stderr].concat();
    (
        out.status.success(),
        String::from_utf8_lossy(&said).into_owned(),
    )
}

/// The made-up project's libraries: name, the table of Cargo.toml that names it (none for one that
/// only another library needs), and its own dependencies.
const LIBRARIES: [(&str, Option<&str>, &str); 7] = [
    (
        "everywhere",
        Some("dependencies"),
        "further = { path = \"../further\" }\n",
    ),
    ("further", None, ""),
    (
        "linuxonly",
        Some("target.'cfg(target_os = \"linux\")'.dependencies"),
        "",
    ),
    (
        "maconly",
        Some("target.'cfg(target_os = \"macos\")'.dependencies"),
        "",
    ),
    (
        "armonly",
        Some("target.'cfg(target_arch = \"aarch64\")'.dependencies"),
        "",
    ),
    ("buildonly", Some("build-dependencies"), ""),
    ("testonly", Some("dev-dependencies"), ""),
];

impl Folder {
    fn new(name: &str) -> Folder {
        let root = std::env::temp_dir().join(format!("kureha-458-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for folder in ["tmp", "out", "unpacked"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        write(&root.join("built"), "the executable\n");
        Folder(root)
    }

    /// The made-up project, with this repository's script and profile in it.
    fn project(&self) -> PathBuf {
        let project = self.0.join("project");
        let mut manifest = String::from(
            "[package]\nname = \"madeup\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
        );
        let mut lock = String::from("version = 4\n");
        let mut needs = Vec::new();
        for (name, table, dependencies) in LIBRARIES {
            let library = self.0.join(name);
            write(
                &library.join("Cargo.toml"),
                &format!(
                    "[package]\nname = \"{name}\"\nversion = \"1.2.3\"\nedition = \"2024\"\n\
                     license = \"MIT\"\n\n[dependencies]\n{dependencies}"
                ),
            );
            write(&library.join("src/lib.rs"), "");
            write(
                &library.join("LICENSE-MIT"),
                &format!("The licence text of {name}.\n"),
            );
            lock += &format!("\n[[package]]\nname = \"{name}\"\nversion = \"1.2.3\"\n");
            if name == "everywhere" {
                lock += "dependencies = [\n \"further\",\n]\n";
            }
            if let Some(table) = table {
                manifest += &format!("\n[{table}]\n{name} = {{ path = \"../{name}\" }}\n");
                needs.push(name);
            }
        }
        needs.sort();
        lock += "\n[[package]]\nname = \"madeup\"\nversion = \"0.1.0\"\ndependencies = [\n";
        for name in needs {
            lock += &format!(" \"{name}\",\n");
        }
        lock += "]\n";
        // The code of others that a library carries, with a licence of its own.
        write(
            &self.0.join("further/vendored/COPYING"),
            "The licence text of what further carries.\n",
        );
        write(&project.join("Cargo.toml"), &manifest);
        write(&project.join("Cargo.lock"), &lock);
        write(&project.join("src/main.rs"), "fn main() {}\n");
        write(&project.join("LICENSE"), "The licence of the project.\n");
        for file in ["scripts/release-pack.sh", PROFILE] {
            let text = std::fs::read_to_string(repository().join(file))
                .unwrap_or_else(|e| panic!("{file}: {e}"));
            write(&project.join(file), &text);
        }
        project
    }

    /// Runs the script of `project`. It must leave nothing in its temp folder either way. (On macOS
    /// the system's own python3 keeps a file there, `xcrun_db`.)
    fn pack(&self, project: &Path, version: &str, system: &str) -> (bool, String) {
        let tmp = self.0.join("tmp");
        let ran = run(Command::new("/bin/sh")
            .arg(project.join("scripts/release-pack.sh"))
            .arg(self.0.join("built"))
            .args([version, system])
            .arg(self.0.join("out"))
            .current_dir(&self.0)
            .env("TMPDIR", &tmp));
        let left: Vec<_> = std::fs::read_dir(&tmp)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|name| name != "xcrun_db")
            .collect();
        assert!(left.is_empty(), "it left {left:?}: {}", ran.1);
        ran
    }

    /// The names of what the folder for the archives holds.
    fn made(&self) -> Vec<String> {
        std::fs::read_dir(self.0.join("out"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    /// What the archive holds, in order of name, and the folder it was unpacked to.
    fn unpack(&self, archive: &str) -> (Vec<String>, PathBuf) {
        let archive = self.0.join("out").join(archive);
        let (listed, names) = run(Command::new("tar").arg("-tzf").arg(&archive));
        assert!(listed, "{names}");
        let mut names: Vec<String> = names.lines().map(str::to_string).collect();
        names.sort();
        let to = self.0.join("unpacked");
        std::fs::remove_dir_all(&to).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let (unpacked, said) = run(Command::new("tar")
            .arg("-xpzf")
            .arg(&archive)
            .arg("-C")
            .arg(&to));
        assert!(unpacked, "{said}");
        (names, to)
    }
}

fn read(path: PathBuf) -> String {
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn an_archive_holds_the_executable_and_the_licences_of_its_system() {
    let folder = Folder::new("systems");
    let project = folder.project();
    for (system, libraries) in [
        ("macos-arm64", &["maconly", "armonly"][..]),
        ("macos-x86_64", &["maconly"]),
        ("linux-x86_64", &["linuxonly"]),
        ("linux-arm64", &["linuxonly", "armonly"]),
    ] {
        let (made, said) = folder.pack(&project, "1.2.3-rehearsal", system);
        assert!(made, "{system}: {said}");
        let (names, unpacked) = folder.unpack(&format!("kureha-1.2.3-rehearsal-{system}.tar.gz"));
        let linux = system.starts_with("linux");
        let mut expected = vec!["LICENSE", "THIRD-PARTY-LICENSES.txt", "kureha"];
        if linux {
            expected.insert(2, "apparmor-kureha");
            assert_eq!(
                read(unpacked.join("apparmor-kureha")),
                read(repository().join(PROFILE)),
                "{system}"
            );
        }
        assert_eq!(names, expected, "{system}");
        assert_eq!(
            read(unpacked.join("LICENSE")),
            "The licence of the project.\n"
        );
        assert_eq!(read(unpacked.join("kureha")), "the executable\n");
        let mode = std::fs::metadata(unpacked.join("kureha"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755, "{system}: {mode:o}");

        let licences = read(unpacked.join("THIRD-PARTY-LICENSES.txt"));
        for (name, _, _) in LIBRARIES {
            let built_in = ["everywhere", "further"].contains(&name) || libraries.contains(&name);
            assert_eq!(
                licences.contains(&format!("\n{name} 1.2.3\n")),
                built_in,
                "{system}: {name} is named"
            );
            assert_eq!(
                licences.contains(&format!("The licence text of {name}.\n")),
                built_in,
                "{system}: the text of {name}"
            );
        }
        assert!(
            licences.contains("The licence text of what further carries.\n"),
            "{system}"
        );
        // Rust's own library: its notices, and the text of the licence they name.
        for text in [
            "Copyright notices for The Rust Standard Library",
            "Permission is hereby granted, free of charge",
        ] {
            assert!(licences.contains(text), "{system}: {text}");
        }
    }
    assert_eq!(folder.made().len(), 4);
}

#[test]
fn a_library_with_no_licence_text_stops_it_by_name() {
    let folder = Folder::new("bare");
    let project = folder.project();
    // `further` keeps the licence of what it carries, which is not its own; that of `linuxonly` is
    // there and empty.
    std::fs::remove_file(folder.0.join("further/LICENSE-MIT")).unwrap();
    write(&folder.0.join("linuxonly/LICENSE-MIT"), "\n");
    for (system, named) in [
        ("linux-x86_64", &["further 1.2.3", "linuxonly 1.2.3"][..]),
        ("macos-arm64", &["further 1.2.3"]),
    ] {
        let (made, said) = folder.pack(&project, "1.2.3", system);
        assert!(!made, "{system}: {said}");
        for name in ["everywhere", "further", "linuxonly", "maconly"] {
            let name = format!("{name} 1.2.3");
            assert_eq!(
                said.contains(&name),
                named.contains(&name.as_str()),
                "{system}: {name}: {said}"
            );
        }
        assert_eq!(folder.made(), [""; 0], "{system}: it left an archive");
    }
}

#[test]
fn a_system_or_a_version_it_does_not_know_makes_no_archive() {
    let folder = Folder::new("unknown");
    let project = folder.project();
    for (version, system) in [
        ("1.2.3", "windows-x86_64"),
        ("v1.2.3", "linux-x86_64"),
        ("1/2", "linux-x86_64"),
    ] {
        let (made, said) = folder.pack(&project, version, system);
        assert!(!made && said.contains("release-pack: "), "{said}");
        assert_eq!(folder.made(), [""; 0], "{version} {system}");
    }
}

#[test]
fn every_library_of_kureha_itself_has_its_licence_text() {
    let folder = Folder::new("itself");
    let system = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "macos-arm64",
        ("macos", "x86_64") => "macos-x86_64",
        ("linux", "x86_64") => "linux-x86_64",
        ("linux", "aarch64") => "linux-arm64",
        other => panic!("kureha is not released for {other:?}"),
    };
    let (made, said) = folder.pack(repository(), "1.2.3", system);
    assert!(made, "{said}");
    let (_, unpacked) = folder.unpack(&format!("kureha-1.2.3-{system}.tar.gz"));
    let licences = read(unpacked.join("THIRD-PARTY-LICENSES.txt"));
    // One it names itself, one further down, and one that carries the code of others.
    for name in ["rusqlite ", "libsqlite3-sys ", "ring "] {
        assert!(licences.contains(&format!("\n{name}")), "{name}");
    }
    assert!(licences.contains("LICENSE-BoringSSL"));
}

/// The home folder is one the person writes in: a rule for every home folder (`@{HOME}`) would let
/// each user of the machine put a program of their own there.
#[test]
fn the_profile_allows_user_namespaces_for_one_persons_file_alone() {
    let profile = read(repository().join(PROFILE));
    let rules: Vec<&str> = profile
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    assert_eq!(
        rules,
        [
            "abi <abi/4.0>,",
            "include <tunables/global>",
            "profile kureha __HOME__/.local/bin/kureha flags=(unconfined) {",
            "userns,",
            "}",
        ]
    );
}

/// The command in the profile's comment, run with a stand-in for `sudo`: it names the one file, and
/// a home folder that AppArmor or sed would read as something else than itself loads nothing. Nor
/// does a profile that cannot be read: what is installed stays as it is.
#[test]
fn the_command_in_the_profile_binds_it_to_one_home_folder() {
    let folder = Folder::new("profile");
    let profile = read(repository().join(PROFILE));
    let command: Vec<&str> = profile
        .lines()
        .filter_map(|line| line.strip_prefix("#   "))
        .collect();
    assert!(!command.is_empty());
    let sudo = "sudo() { echo \"$*\" >>\"$ASKED\"; [ \"$1\" != tee ] || cat >\"$WRITTEN\"; }\n";
    let command = format!("{sudo}{}", command.join("\n"));
    let (written, asked) = (folder.0.join("written"), folder.0.join("asked"));
    let there = repository().join("scripts");
    for (home, from, taken) in [
        ("some-one.2_a", &there, true),
        ("some-one.2_a", &folder.0, false),
        ("team*", &there, false),
        ("a&b", &there, false),
        ("a|b", &there, false),
        ("a?", &there, false),
        ("a[bc]", &there, false),
        ("a{b,c}", &there, false),
        ("a@{HOME}", &there, false),
        ("a b", &there, false),
        ("a\"b", &there, false),
        ("a\n", &there, false),
        ("a\nb", &there, false),
        ("a\n/b", &there, false),
    ] {
        for file in [&written, &asked] {
            let _ = std::fs::remove_file(file);
        }
        let home = folder.0.join("homes").join(home);
        std::fs::create_dir_all(&home).unwrap();
        let (_, said) = run(Command::new("/bin/sh")
            .arg("-c")
            .arg(&command)
            .current_dir(from)
            .env("HOME", &home)
            .env("WRITTEN", &written)
            .env("ASKED", &asked));
        if !taken {
            assert!(!written.exists() && !asked.exists(), "{home:?}: {said}");
            assert!(said.contains("nothing was loaded\n"), "{home:?}: {said}");
            continue;
        }
        assert_eq!(said, "", "{home:?}");
        assert_eq!(
            read(asked.clone()),
            "tee /etc/apparmor.d/kureha\napparmor_parser -r /etc/apparmor.d/kureha\n"
        );
        let rule = format!(
            "\nprofile kureha {}/.local/bin/kureha flags=(unconfined) {{\n  userns,\n}}\n",
            home.canonicalize().unwrap().display()
        );
        assert!(read(written.clone()).ends_with(&rule), "{home:?}");
    }
}
