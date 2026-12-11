use std::io::IsTerminal;
use tt::git::Git;
use tt::ui::app::{self, Mode};
use tt::{forge, model, ui};

const USAGE: &str = "tt           show the current stack
tt e[dit]    explore and modify the stack
tt m[ove]    pick a branch of the stack and check it out
tt r[estack] put stale branches back on the branches below them
tt s[ubmit]  publish the stack: push, create pull requests, link them
tt rs        restack, then submit";

/// Restack from the command line. Returns whether the stack is in order.
fn restack(git: &Git) -> anyhow::Result<bool> {
    use ui::cli::Restacked;
    Ok(match ui::cli::restack(git, forge::detect().as_ref())? {
        Restacked::Nothing => {
            println!("Nothing to restack.");
            true
        }
        Restacked::Done => {
            println!("Restacked.");
            true
        }
        Restacked::Stopped => {
            eprintln!("tt: the rebase stopped. Resolve the conflicts, `git add` them and run `git rebase --continue`.");
            false
        }
    })
}

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_default();
    let mut git = Git::new(".");
    if git.git_dir().is_err() {
        eprintln!("tt: not inside a git repository");
        std::process::exit(1);
    }
    let result = match arg.as_str() {
        "" => model::load(&git, forge::detect().as_ref()).map(|view| {
            let tty = std::io::stdout().is_terminal();
            let width = ratatui::crossterm::terminal::size().map_or(100, |(w, _)| w);
            let links = ui::hyperlinks_supported(|k| std::env::var(k).ok(), tty);
            for line in ui::print::render(&view, if tty { width } else { 200 }, tty, links) {
                println!("{line}");
            }
        }),
        "e" | "edit" => app::run(git, forge::detect(), Mode::Edit),
        "m" | "move" => app::run(git, forge::detect(), Mode::Move),
        "s" | "submit" => ui::submit::run_cli(&git, forge::detect().as_ref()),
        "r" | "restack" | "rs" => {
            // git's own output is the progress report.
            git.show_output = true;
            match restack(&git) {
                Ok(true) if arg == "rs" => ui::submit::run_cli(&git, forge::detect().as_ref()),
                Ok(true) => Ok(()),
                Ok(false) => std::process::exit(1),
                Err(e) => Err(e),
            }
        }
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            Ok(())
        }
        other => {
            eprintln!("tt: unknown command `{other}`\n{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("tt: {e}");
        std::process::exit(1);
    }
}
