//! A QR code drawn in a terminal with half blocks, two rows of modules to a line.

use qrcodegen::{QrCode, QrCodeEcc};

/// Modules of light margin on each side. The standard asks for four; two scan fine off a
/// screen and keep the code inside an 80 by 24 terminal.
const QUIET: i32 = 2;

/// The lines of a QR for `text`. With `colour`, black on a forced white background, so it
/// reads the same on a dark terminal as on a light one. Without, the glyphs alone, light
/// modules as no-break spaces so that nothing trims them.
pub fn lines(text: &str, colour: bool) -> Option<Vec<String>> {
    let code = QrCode::encode_text(text, QrCodeEcc::Medium).ok()?;
    let size = code.size();
    let mut out = Vec::new();
    for y in (-QUIET..size + QUIET).step_by(2) {
        let line: String = (-QUIET..size + QUIET)
            .map(|x| match (code.get_module(x, y), code.get_module(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) if colour => ' ',
                (false, false) => '\u{a0}',
            })
            .collect();
        // 22 ends the dim that a cliclack note puts on its body, which would grey the black.
        out.push(if colour { format!("\x1b[22;30;107m{line}\x1b[0m") } else { line });
    }
    Some(out)
}

/// How many columns `lines` takes for `text`.
pub fn width(text: &str) -> Option<usize> {
    let code = QrCode::encode_text(text, QrCodeEcc::Medium).ok()?;
    Some((code.size() + 2 * QUIET) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "https://fujitsu.trout-saury.ts.net/pair#ABCD-EFGH";

    #[test]
    fn a_pairing_link_fits_an_80_by_24_terminal() {
        let plain = lines(LINK, false).unwrap();
        // Version 4 at medium correction: 33 modules, plus the margin, two rows to a line.
        assert_eq!(width(LINK), Some(37));
        assert_eq!(plain.len(), 19);
        assert!(plain.iter().all(|l| l.chars().count() == 37));
    }

    #[test]
    fn its_margin_is_light_and_its_corners_are_finder_patterns() {
        let plain = lines(LINK, false).unwrap();
        assert!(plain[0].chars().all(|c| c == '\u{a0}'), "the top margin is light");
        // The second line holds module rows 0 and 1: the finder's top edge over its hollow.
        assert_eq!(plain[1].chars().skip(2).take(7).collect::<String>(), "█▀▀▀▀▀█");
    }

    #[test]
    fn colour_wraps_each_line_in_black_on_white_and_resets() {
        let coloured = lines(LINK, true).unwrap();
        assert!(coloured.iter().all(|l| l.starts_with("\x1b[22;30;107m") && l.ends_with("\x1b[0m")));
    }
}
