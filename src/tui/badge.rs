//! The avatar badge shown before a sender's name in the terminal's room view.
//!
//! A terminal cannot draw the web dashboard's 5x5 pixel picture reliably, so
//! the badge is the avatar's one-cell glyph and a space (two cells, so names
//! stay aligned), drawn in the avatar colour, and the name takes the same
//! colour. The identity itself is [`crate::avatar::Avatar`].

use ratatui::{
    style::{Color, Modifier, Style},
    text::Span,
};

use crate::avatar::Avatar;

/// How many colours the terminal can show the avatar in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorSupport {
    /// `NO_COLOR` is set: the glyph is shown without any colour.
    None,
    /// The 256-colour palette: the nearest entry is used.
    Ansi256,
    /// 24-bit colour: the exact avatar colour.
    TrueColor,
}

impl ColorSupport {
    /// Decide from the values of `NO_COLOR` and `COLORTERM`. `NO_COLOR` wins
    /// when it is set to anything but the empty string (no-color.org);
    /// `COLORTERM` of `truecolor` or `24bit` means 24-bit colour; anything
    /// else gets the 256-colour approximation.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::tui::ColorSupport;
    /// assert_eq!(ColorSupport::from_values(Some("1"), Some("truecolor")), ColorSupport::None);
    /// assert_eq!(ColorSupport::from_values(Some(""), Some("24bit")), ColorSupport::TrueColor);
    /// assert_eq!(ColorSupport::from_values(None, None), ColorSupport::Ansi256);
    /// ```
    pub fn from_values(no_color: Option<&str>, colorterm: Option<&str>) -> Self {
        if no_color.is_some_and(|v| !v.is_empty()) {
            Self::None
        } else if colorterm.is_some_and(|v| matches!(v, "truecolor" | "24bit")) {
            Self::TrueColor
        } else {
            Self::Ansi256
        }
    }

    /// Read `NO_COLOR` and `COLORTERM` from the process environment.
    pub fn from_env() -> Self {
        let get = |k| std::env::var(k).ok();
        Self::from_values(get("NO_COLOR").as_deref(), get("COLORTERM").as_deref())
    }
}

/// The nearest xterm-256 entry (the 6x6x6 cube or the grey ramp) to `rgb`.
///
/// # Examples
///
/// ```
/// use mentischat::tui::nearest_256;
/// assert_eq!(nearest_256([255, 255, 255]), 231);
/// assert_eq!(nearest_256([0, 0, 0]), 16);
/// ```
pub fn nearest_256([r, g, b]: [u8; 3]) -> u8 {
    const LEVELS: [i32; 6] = [0, 95, 135, 175, 215, 255];
    let level = |c: u8| {
        (0..6)
            .min_by_key(|&i| (LEVELS[i] - i32::from(c)).abs())
            .unwrap_or(0)
    };
    let (ri, gi, bi) = (level(r), level(g), level(b));
    let cube = [LEVELS[ri], LEVELS[gi], LEVELS[bi]];
    let grey_i = ((i32::from(r) + i32::from(g) + i32::from(b)) / 3 - 8).clamp(0, 230) / 10;
    let grey = 8 + 10 * grey_i.min(23);
    let dist = |p: [i32; 3]| {
        [r, g, b]
            .iter()
            .zip(p)
            .map(|(&c, q)| (i32::from(c) - q).pow(2))
            .sum::<i32>()
    };
    if dist([grey; 3]) < dist(cube) {
        (232 + grey_i.min(23)) as u8
    } else {
        (16 + 36 * ri + 6 * gi + bi) as u8
    }
}

/// The ratatui colour for `avatar` at `support`, or `None` without colour.
pub fn avatar_color(avatar: &Avatar, support: ColorSupport) -> Option<Color> {
    let [r, g, b] = avatar.rgb_bytes();
    match support {
        ColorSupport::None => None,
        ColorSupport::TrueColor => Some(Color::Rgb(r, g, b)),
        ColorSupport::Ansi256 => Some(Color::Indexed(nearest_256([r, g, b]))),
    }
}

/// The two spans that lead a message line: the badge (glyph and a space, two
/// cells) and the sender's name with `suffix`, both in the avatar colour.
/// The operator gets its fixed crown. Without colour the name is only bold.
///
/// # Examples
///
/// ```
/// use mentischat::tui::{sender_spans, ColorSupport};
/// let [badge, name] = sender_spans("Vega", false, ColorSupport::None, ": ");
/// assert_eq!(badge.content, "◊ ");
/// assert_eq!(name.content, "Vega: ");
/// ```
pub fn sender_spans(
    name: &str,
    is_operator: bool,
    support: ColorSupport,
    suffix: &str,
) -> [Span<'static>; 2] {
    let avatar = Avatar::for_member(name, is_operator);
    let style = avatar_color(&avatar, support).map_or_else(Style::new, |c| Style::new().fg(c));
    [
        Span::styled(format!("{} ", avatar.glyph()), style),
        Span::styled(
            format!("{}{suffix}", super::plain(name)),
            style.add_modifier(Modifier::BOLD),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `NO_COLOR` beats `COLORTERM`, but an empty `NO_COLOR` does not count.
    #[test]
    fn test_color_support_from_values() {
        use ColorSupport::{Ansi256, TrueColor};
        assert_eq!(
            ColorSupport::from_values(Some("1"), Some("24bit")),
            ColorSupport::None
        );
        assert_eq!(ColorSupport::from_values(Some(""), None), Ansi256);
        assert_eq!(
            ColorSupport::from_values(None, Some("truecolor")),
            TrueColor
        );
        assert_eq!(ColorSupport::from_values(None, Some("yes")), Ansi256);
    }

    /// The nearest 256-colour entry is the exact cube or grey match when one
    /// exists and always a valid index.
    #[test]
    fn test_nearest_256_known_points() {
        assert_eq!(nearest_256([255, 0, 0]), 196);
        assert_eq!(nearest_256([128, 128, 128]), 244);
        assert_eq!(nearest_256([95, 135, 175]), 67);
        for p in crate::avatar::PALETTE {
            assert!(nearest_256([(p >> 16) as u8, (p >> 8) as u8, p as u8]) >= 16);
        }
        // A 256-colour terminal keeps the colour words apart (grey is gray).
        let words: std::collections::HashSet<u8> = crate::avatar::COLOUR_WORDS
            .iter()
            .map(|(word, _)| nearest_256(Avatar::for_name(word).rgb_bytes()))
            .collect();
        assert_eq!(words.len(), crate::avatar::COLOUR_WORDS.len() - 1);
    }

    /// The operator's badge is the crown whatever it is called, and control
    /// characters in a name are neutralised in the name span.
    #[test]
    fn test_operator_badge_and_sanitised_name() {
        let [badge, _] = sender_spans("Anyone", true, ColorSupport::TrueColor, "");
        assert_eq!(badge.content, "♛ ");
        let [_, name] = sender_spans("a\u{1b}[31mb", false, ColorSupport::None, "");
        assert!(!name.content.contains('\u{1b}'));
    }
}
