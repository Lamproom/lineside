//! Which keys take a region, so the lamp and the drawer name the ones you
//! press. niri does not list its binds over IPC, so its config is read.

/// The keys niri's config binds to `lineside region`, as `Super+P`.
pub fn niri_region(config: &str) -> Option<String> {
    config.lines().find_map(|line| {
        let line = line.trim();
        if line.starts_with("//") || line.starts_with("/-") {
            return None;
        }
        let (head, action) = line.split_once('{')?;
        let keys = head.split_whitespace().next()?;
        let words: Vec<&str> = action
            .split(['"', ' ', ';', '}'])
            .filter(|w| !w.is_empty())
            .collect();
        match words.as_slice() {
            ["spawn" | "spawn-sh", rest @ ..] if takes_region(rest) => Some(named(keys)),
            _ => None,
        }
    })
}

/// Whether a command line is `lineside region`, wherever it is installed.
pub fn takes_region(words: &[&str]) -> bool {
    matches!(words, [bin, "region"] if bin.rsplit('/').next() == Some("lineside"))
}

/// `Mod+Shift+P` as it reads on the keyboard.
fn named(keys: &str) -> String {
    let parts: Vec<&str> = keys
        .split('+')
        .map(|k| match k {
            "Mod" | "Super" | "Win" => "Super",
            k => k,
        })
        .collect();
    parts.join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_niris_bind() {
        let config = r#"
binds {
    // Mod+O { spawn "lineside" "region"; }
    Mod+Ctrl+P hotkey-overlay-title="Monitor" { spawn "lineside" "monitor" "--focused"; }
    Mod+P hotkey-overlay-title="Screenshot region: lineside" { spawn "lineside" "region"; }
}"#;
        assert_eq!(niri_region(config).as_deref(), Some("Super+P"));
        assert_eq!(
            niri_region("Print { spawn-sh \"/usr/bin/lineside region\"; }").as_deref(),
            Some("Print")
        );
        assert_eq!(niri_region("Mod+P { screenshot; }"), None);
    }
}
