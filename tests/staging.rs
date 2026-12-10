mod common;
use common::Repo;
use tt::diff::{self, Source};

#[test]
fn stage_and_unstage_one_of_two_hunks() {
    let r = Repo::new();
    let body: String = (1..=30).map(|i| format!("line {i}\n")).collect();
    r.commit("f.txt", &body, "f");
    r.write(
        "f.txt",
        &body.replace("line 2\n", "line two\n").replace("line 29\n", "line twenty-nine\n"),
    );
    r.write("new.txt", "untracked\n");

    let files = diff::load(&r.git, &Source::WorkingCopy).unwrap();
    assert_eq!(
        files.iter().map(|f| (f.path.as_str(), f.status)).collect::<Vec<_>>(),
        [("f.txt", 'M'), ("new.txt", '?')]
    );
    assert_eq!(files[0].hunks.len(), 2);

    diff::toggle_hunk(&r.git, &Source::WorkingCopy, &files[0], 1).unwrap();
    let cached = r.g(&["diff", "--cached"]);
    assert!(cached.contains("twenty-nine") && !cached.contains("line two"));

    let staged = diff::load(&r.git, &Source::Staged).unwrap();
    diff::toggle_hunk(&r.git, &Source::Staged, &staged[0], 0).unwrap();
    assert_eq!(r.g(&["diff", "--cached"]), "");

    // Untracked files can only be staged whole.
    diff::toggle_hunk(&r.git, &Source::WorkingCopy, &files[1], 0).unwrap();
    assert_eq!(r.g(&["diff", "--cached", "--name-only"]), "new.txt");
    let staged = diff::load(&r.git, &Source::Staged).unwrap();
    diff::toggle_file(&r.git, &Source::Staged, &staged[0]).unwrap();
    assert_eq!(r.g(&["diff", "--cached", "--name-only"]), "");
}
