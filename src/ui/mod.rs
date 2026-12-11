pub mod app;
pub mod cli;
pub mod explorer;
pub mod print;
pub mod submit;
pub mod timeline;

/// Whether the terminal renders OSC 8 hyperlinks. There is no way to ask a
/// terminal, so this goes by what terminals announce about themselves.
/// `FORCE_HYPERLINK=1` or `=0` overrides the guess.
pub fn hyperlinks_supported(env: impl Fn(&str) -> Option<String>, is_tty: bool) -> bool {
    if let Some(force) = env("FORCE_HYPERLINK") {
        return force != "0";
    }
    let term = env("TERM").unwrap_or_default();
    // Multiplexers pass links through only when configured to; assume not.
    if !is_tty || term == "dumb" || env("TMUX").is_some() || term.starts_with("screen") || term.starts_with("tmux") {
        return false;
    }
    let program = env("TERM_PROGRAM").unwrap_or_default();
    ["iTerm.app", "WezTerm", "vscode", "ghostty", "Hyper", "Tabby", "rio", "WarpTerminal"].contains(&program.as_str())
        || ["kitty", "alacritty", "foot", "ghostty", "wezterm"]
            .iter()
            .any(|t| term.contains(t))
        || ["KITTY_WINDOW_ID", "WT_SESSION", "KONSOLE_VERSION", "DOMTERM"]
            .iter()
            .any(|v| env(v).is_some())
        || env("VTE_VERSION").and_then(|v| v.parse::<u32>().ok()).is_some_and(|v| v >= 5000)
}

#[cfg(test)]
mod tests {
    use super::hyperlinks_supported;

    fn with(vars: &[(&str, &str)], tty: bool) -> bool {
        hyperlinks_supported(|k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string()), tty)
    }

    #[test]
    fn hyperlink_detection() {
        assert!(with(&[("TERM_PROGRAM", "iTerm.app"), ("TERM", "xterm-256color")], true));
        assert!(with(&[("TERM", "xterm-kitty")], true));
        assert!(with(&[("VTE_VERSION", "7600"), ("TERM", "xterm-256color")], true));
        assert!(!with(&[("TERM_PROGRAM", "Apple_Terminal"), ("TERM", "xterm-256color")], true));
        assert!(!with(&[("TERM_PROGRAM", "iTerm.app")], false), "not a terminal");
        assert!(!with(&[("TERM_PROGRAM", "iTerm.app"), ("TMUX", "/tmp/x")], true));
        assert!(with(&[("FORCE_HYPERLINK", "1")], false));
        assert!(!with(&[("FORCE_HYPERLINK", "0"), ("TERM_PROGRAM", "iTerm.app")], true));
    }
}
