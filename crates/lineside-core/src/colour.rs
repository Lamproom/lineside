//! Colour picks: the hex of a pixel and the nearest Lamproom token, which
//! is the question you are asking when you check a drawer against the
//! suite's palette.

use bar_anchor::palette::{self, Rgb};

pub fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

/// `#rrggbb`, or `None` for anything else.
pub fn parse(s: &str) -> Option<Rgb> {
    let h = s
        .strip_prefix('#')
        .filter(|h| h.len() == 6 && h.is_ascii())?;
    let part = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    h.chars()
        .all(|c| c.is_ascii_hexdigit())
        .then(|| Some((part(0)?, part(2)?, part(4)?)))?
}

/// The nearest token by name (`@ba_<name>` in a stylesheet) and how far
/// off it is: 0 is an exact match. Distance is in plain RGB, which is
/// enough to tell "this is frost" from "this is near frost".
pub fn nearest(c: Rgb) -> (&'static str, f64) {
    palette::active()
        .tokens()
        .into_iter()
        .map(|(name, t)| {
            let d = |a: u8, b: u8| (a as f64 - b as f64).powi(2);
            (name, (d(c.0, t.0) + d(c.1, t.1) + d(c.2, t.2)).sqrt())
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .expect("the palette has tokens")
}

/// `#88c0d0 · frost (@ba_frost) · exact`, or `near frost` within a small
/// distance, or `no suite token` past it.
pub fn describe(c: Rgb) -> String {
    let (name, d) = nearest(c);
    let how = if d == 0.0 {
        format!("{name} (@ba_{name}) \u{b7} exact")
    } else if d <= 24.0 {
        format!("near {name} (@ba_{name}) \u{b7} not a suite token")
    } else {
        "not near a suite token".to_string()
    };
    format!("{} \u{b7} {how}", hex(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_what_it_prints() {
        assert_eq!(parse("#88C0d0"), Some((0x88, 0xc0, 0xd0)));
        for bad in [
            "88c0d0",
            "#88c0d",
            "#88c0d0f",
            "#+8c0d0",
            "red",
            "#\u{e9}\u{e9}\u{e9}",
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn exact_near_and_far() {
        assert_eq!(hex((0x88, 0xc0, 0xd0)), "#88c0d0");
        let frost = bar_anchor::palette::active().frost;
        assert_eq!(nearest(frost).1, 0.0);
        assert!(describe(frost).ends_with("exact"), "{}", describe(frost));
        assert!(describe((0x8f, 0xbc, 0xbb)).contains("near "));
        assert!(describe((0xff, 0x00, 0xff)).contains("not near"));
    }
}
