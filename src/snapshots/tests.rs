use super::*;
use crate::settings::Config;

#[test]
fn undo_checks_all_conflicts_before_changing_files() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("project");
    fs::create_dir(&work).unwrap();
    let mut s = Session::new(&root.path().join("state"), &work, Config::default(), false).unwrap();
    fs::write(work.join("old"), "before\n").unwrap();
    let checkpoint = start(&s).unwrap().unwrap();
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
