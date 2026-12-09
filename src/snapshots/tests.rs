use super::*;

#[test]
fn rewind_preserves_edits_between_turns_and_restores_a_link_object() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    fs::create_dir(&cwd).unwrap();
    let mut s = Session::new(&root.path().join("state"), &cwd, Config::default(), false).unwrap();
    fs::write(cwd.join("first"), "A").unwrap();
    let outside = root.path().join("outside");
    fs::write(&outside, "initial").unwrap();
    let link = cwd.join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    #[cfg(windows)]
    if let Err(e) = std::os::windows::fs::symlink_file(&outside, &link) {
        if e.raw_os_error() == Some(1314) {
            eprintln!("symlink privilege unavailable");
            return;
        }
        panic!("{e}")
    }
    let a = start(&s, "Fixture turn").unwrap().unwrap();
    fs::write(cwd.join("first"), "B").unwrap();
    fs::remove_file(&link).unwrap();
    finish(&s, &a).unwrap();
    fs::write(cwd.join("person"), "independent edit").unwrap();
    fs::write(&outside, "later edit").unwrap();
    let b = start(&s, "Fixture turn").unwrap().unwrap();
    fs::write(cwd.join("second"), "agent").unwrap();
    finish(&s, &b).unwrap();
    rewind(&mut s, &a, true, true).unwrap();
    assert_eq!(fs::read_to_string(cwd.join("first")).unwrap(), "A");
    assert!(!cwd.join("second").exists());
    assert!(fs::symlink_metadata(link).unwrap().file_type().is_symlink());
    assert_eq!(fs::read_to_string(outside).unwrap(), "later edit");
    assert_eq!(
        fs::read_to_string(cwd.join("person")).unwrap(),
        "independent edit"
    );
}

use crate::settings::Config;

#[test]
fn undo_checks_all_conflicts_before_changing_files() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("project");
    fs::create_dir(&work).unwrap();
    let mut s = Session::new(&root.path().join("state"), &work, Config::default(), false).unwrap();
    fs::write(work.join("old"), "before\n").unwrap();
    let checkpoint = start(&s, "Fixture turn").unwrap().unwrap();
    fs::write(work.join("old"), "after\n").unwrap();
    fs::write(work.join("added"), "agent").unwrap();
    finish(&s, &checkpoint).unwrap();
    assert!(diff(&s, "").unwrap().contains("M old"));
    fs::write(work.join("old"), "person\n").unwrap();
    assert!(undo(&mut s).unwrap_err().to_string().contains("conflict"));
    assert!(work.join("added").exists());
    fs::write(work.join("old"), "after\n").unwrap();
    assert_eq!(undo(&mut s).unwrap(), 2);
    assert_eq!(fs::read_to_string(work.join("old")).unwrap(), "before\n");
    assert!(!work.join("added").exists());
}

#[test]
fn nested_repository_checkpoint_never_restores_its_contents() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("project");
    let nested = work.join("lib");
    fs::create_dir_all(&nested).unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .current_dir(&nested)
                .args([
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@localhost",
                    "-c",
                    "commit.gpgsign=false"
                ])
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    };
    git(&["init", "-q"]);
    git(&["commit", "--allow-empty", "-qm", "first"]);
    let mut s = Session::new(&root.path().join("state"), &work, Config::default(), false).unwrap();
    let cp = start(&s, "nested change").unwrap().unwrap();
    git(&["commit", "--allow-empty", "-qm", "next"]);
    fs::write(work.join("ordinary"), "keep").unwrap();
    finish(&s, &cp).unwrap();
    assert!(
        undo(&mut s)
            .unwrap_err()
            .to_string()
            .contains("nested Git repository at lib")
    );
    assert!(nested.join(".git").is_dir() && work.join("ordinary").exists());
    assert!(entries(&s).unwrap().contains(&cp));
}
