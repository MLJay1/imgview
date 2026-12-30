//! Shortens names and paths that are too long for their place, so that nothing is cut off in the
//! middle of a letter.

use crate::core::paint::TextStyle;
use serde::{Deserialize, Serialize};

/// Which part of a long name or path is left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LongNames {
    /// `Photos / … / 30 Videos`
    #[default]
    Middle,
    /// `… / 2026-05 Italy / 30 Videos`
    Start,
    /// `Photos / 2026 / 2026-05 It…`
    End,
    /// `Pho…s / 2026 / 202…aly / 30 …eos`: every folder stays, long ones get shorter.
    EachFolder,
}

const SEPARATOR: &str = " / ";
/// Shorter pieces of a folder name don't tell anything.
const MIN_FOLDER_W: f32 = 34.0;

/// Widths of the characters from space to `~` in Segoe UI, in thousandths of the font size.
#[rustfmt::skip]
const REGULAR: [u16; 95] = [
    274,284,392,591,539,818,800,230,302,302,417,684,217,400,217,390,539,539,539,539,539,539,539,539,
    539,539,217,217,684,684,684,448,955,645,573,619,701,506,488,686,710,266,357,580,471,898,748,754,
    560,754,598,531,524,687,621,934,590,553,570,302,379,302,684,415,268,509,588,462,589,523,313,589,
    566,242,242,497,242,861,566,586,588,589,348,424,339,566,479,723,459,484,452,302,239,302,684,
];
/// The same in Segoe UI Semibold.
#[rustfmt::skip]
const SEMIBOLD: [u16; 95] = [
    275,304,438,591,555,840,715,258,332,332,434,694,241,402,241,414,555,402,555,555,576,555,558,536,
    555,558,241,241,694,694,694,444,955,671,604,621,717,518,502,697,735,292,396,611,489,924,767,756,
    584,756,623,544,552,703,642,966,619,577,587,332,405,332,694,415,289,522,603,470,603,531,345,603,
    582,261,261,525,261,886,583,597,603,603,370,431,361,583,507,756,501,508,464,332,278,332,694,
];

fn char_width(c: char, bold: bool) -> f32 {
    let ascii = (c as usize).checked_sub(32);
    match ascii.and_then(|i| if bold { SEMIBOLD.get(i) } else { REGULAR.get(i) }) {
        Some(width) => f32::from(*width) / 1000.0,
        None if c == '…' => 0.74,
        // Other European letters; everything else is about as wide as it is high.
        None if (c as u32) < 0x500 && c.is_lowercase() => 0.66,
        None if (c as u32) < 0x500 => 0.9,
        None if ('\u{2010}'..='\u{2027}').contains(&c) => 0.95,
        None => 1.2,
    }
}

/// About as wide as the renderers draw it, rather a little too much than too little.
pub fn text_width(text: &str, style: TextStyle) -> f32 {
    let bold = style == TextStyle::Title;
    let size = match style {
        TextStyle::Title => 15.0,
        TextStyle::Body => 13.0,
        TextStyle::BodyCenter => 12.5,
        TextStyle::Small => 11.5,
        TextStyle::SmallCenter => 11.0,
    };
    // Linux uses the font of the system, and some, like DejaVu Sans, are a good deal wider.
    let size = if cfg!(windows) { size * 1.01 } else { size * 1.18 };
    text.chars().map(|c| char_width(c, bold)).sum::<f32>() * size
}

/// `text`, or as much of it as fits into `width`. At least "…".
pub fn fit(text: &str, style: TextStyle, width: f32, how: LongNames) -> String {
    let fits = |s: &str| text_width(s, style) <= width;
    if fits(text) {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let shortened = |keep: usize| {
        let (left, right) = match how {
            LongNames::Start => (0, keep),
            LongNames::End => (keep, 0),
            LongNames::Middle | LongNames::EachFolder => (keep - keep / 2, keep / 2),
        };
        let left: String = chars[..left].iter().collect();
        let right: String = chars[chars.len() - right..].iter().collect();
        format!("{}…{}", left.trim_end(), right.trim_start())
    };
    let (mut keep, mut too_many) = (0, chars.len());
    while keep + 1 < too_many {
        let middle = usize::midpoint(keep, too_many);
        if fits(&shortened(middle)) {
            keep = middle;
        } else {
            too_many = middle;
        }
    }
    shortened(keep)
}

/// Like `fit` for folders below each other, first the outermost. Rather leaves out whole folders
/// than parts of their names, and never the last folder.
pub fn fit_path(folders: &[String], style: TextStyle, width: f32, how: LongNames) -> String {
    let whole = folders.join(SEPARATOR);
    let fits = |s: &str| text_width(s, style) <= width;
    let count = folders.len();
    if count < 2 || fits(&whole) {
        return fit(&whole, style, width, how);
    }
    // How many folders are left at the end.
    let ends = |least: usize| (least..count).rev().map(|n| folders[count - n..].join(SEPARATOR));
    let shorter = match how {
        LongNames::End => return fit(&whole, style, width, how),
        LongNames::Start => None,
        LongNames::Middle => ends(1)
            .skip(1)
            .map(|end| format!("{}{SEPARATOR}…{SEPARATOR}{end}", folders[0]))
            .find(|s| fits(s)),
        LongNames::EachFolder => {
            // The longest names lose the most: all get the same limit.
            let limited = |limit: f32| {
                let names: Vec<String> = folders.iter().map(|f| fit(f, style, limit, how)).collect();
                names.join(SEPARATOR)
            };
            let (mut limit, mut too_wide) = (MIN_FOLDER_W, width);
            while too_wide - limit > 1.0 {
                let middle = f32::midpoint(limit, too_wide);
                if fits(&limited(middle)) {
                    limit = middle;
                } else {
                    too_wide = middle;
                }
            }
            Some(limited(limit)).filter(|s| fits(s))
        }
    };
    shorter
        .or_else(|| ends(1).map(|end| format!("…{SEPARATOR}{end}")).find(|s| fits(s)))
        .unwrap_or_else(|| fit(&folders[count - 1], style, width, how))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_paths_keep_what_was_asked_for() {
        let path = ["Fotos", "2026", "2026-05 Italien Urlaub", "30 Videos"].map(String::from);
        let style = TextStyle::Title;
        let show = |how, width| fit_path(&path, style, width, how);
        for how in [LongNames::Middle, LongNames::Start, LongNames::End, LongNames::EachFolder] {
            assert_eq!(show(how, 900.0), "Fotos / 2026 / 2026-05 Italien Urlaub / 30 Videos");
            for width in (20..400).step_by(7) {
                let text = show(how, width as f32);
                assert!(text_width(&text, style) <= width as f32, "{how:?} {width}: {text}");
            }
        }
        assert_eq!(show(LongNames::Middle, 200.0), "Fotos / … / 30 Videos");
        assert_eq!(show(LongNames::Start, 290.0), "… / 2026-05 Italien Urlaub / 30 Videos");
        assert_eq!(show(LongNames::Middle, 110.0), "… / 30 Videos");
        assert!(show(LongNames::End, 200.0).starts_with("Fotos / 2026 / 2026-05"));
        let each = show(LongNames::EachFolder, 250.0);
        assert!(each.starts_with("Fotos / 2026 / 202") && each.ends_with("b / 30 Videos"), "{each}");
    }

    #[test]
    fn long_names_lose_the_chosen_part() {
        let show = |how| fit("2026-05 Italien Urlaub", TextStyle::Small, 80.0, how);
        assert!(show(LongNames::Start).starts_with('…') && show(LongNames::Start).ends_with("Urlaub"));
        assert!(show(LongNames::End).ends_with('…') && show(LongNames::End).starts_with("2026-05"));
        let middle = show(LongNames::Middle);
        assert!(middle.starts_with("2026") && middle.ends_with("laub"), "{middle}");
        assert_eq!(fit("äöü", TextStyle::Small, 1.0, LongNames::Middle), "…");
    }
}
