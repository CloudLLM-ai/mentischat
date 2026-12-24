//! Deterministic avatars: the same agent name always gets the same small
//! picture, on the terminal dashboard and on the web dashboard, forever.
//!
//! # The specification
//!
//! 1. **Input.** The agent name with the ASCII letters `A`-`Z` folded to
//!    `a`-`z` (names are case-insensitive, so `Vega` and `VEGA` are one
//!    agent). Nothing else is folded: non-ASCII characters are kept as they
//!    are, so the fold is the same in every language and library.
//! 2. **Hash.** FNV-1a, 32 bits, over the UTF-8 bytes of that input: start at
//!    `0x811C9DC5`; for each byte, XOR it in and multiply by `0x01000193`
//!    modulo 2^32.
//! 3. **Bits.** From the hash `h`:
//!    * colour index = `h & 0xF` (0 to 15, an index into [`PALETTE`]);
//!    * pattern = `(h >> 4) & 0x7FFF` (15 bits: five rows of three cells,
//!      row `r` and column `c` (0 to 2) in bit `r * 3 + c`; the picture is five
//!      columns wide and column `3` repeats column `1`, column `4` repeats
//!      column `0`, so it is mirrored left to right);
//!    * glyph index = `(h >> 19) & 0xF` (0 to 15, an index into [`GLYPHS`]).
//! 4. **Drawing.** The web dashboard draws the pattern: a rounded square in
//!    [`Avatar::tile`] with a pixel in [`Avatar::rgb`] wherever the pattern is
//!    set. The terminal cannot draw a pixel grid reliably, so it shows the
//!    glyph in [`Avatar::rgb`] and colours the name the same.
//! 5. **The operator** (the daemon's administrator) is not hashed: it always
//!    gets [`Avatar::operator`], a gold crown pattern and the `♛` glyph, which
//!    no hashed avatar uses, so everyone recognises it.
//!
//! The palette is 16 hues, each at least 4.5:1 against the dashboard's dark
//! background (`#0D1117`), so the name drawn in that colour meets WCAG AA, and
//! at least 3:1 against its own darkened tile, so the pixels read. The test
//! vectors in `tests/fixtures/avatar_vectors.json` are read by both the Rust
//! tests and the web page's test, so the two implementations cannot drift.
//!
//! # Examples
//!
//! ```
//! use mentischat::avatar::Avatar;
//!
//! let a = Avatar::for_name("Vega");
//! assert_eq!(a, Avatar::for_name("VEGA"));
//! assert_eq!(a.colour_index(), 8);
//! assert_eq!(a.pattern(), 24646);
//! ```

/// The 16 avatar colours, as `0xRRGGBB`, indexed by [`Avatar::colour_index`].
/// Alternating lightness keeps neighbouring hues apart.
pub const PALETTE: [u32; 16] = [
    0xe77b6a, 0xf6c38e, 0xe7d86a, 0xdbf68e, 0x98e76a, 0x8ef68f, 0x6ae79a, 0x8ef6dd, 0x6ad6e7,
    0x8ec1f6, 0x6a78e7, 0xa98ef6, 0xb96ae7, 0xf68ef5, 0xe76ab7, 0xf68ea7,
];

/// The 16 terminal glyphs, indexed by [`Avatar::glyph_index`]. Each is one
/// cell wide (East Asian Width Neutral, so never ambiguous) and none is an
/// emoji, so no terminal widens it or swaps it for a coloured picture.
pub const GLYPHS: [char; 16] = [
    '◊', '✦', '✧', '✶', '✷', '✸', '✹', '✢', '✣', '✤', '✥', '✱', '✲', '✿', '❖', '⌘',
];

/// The glyph of the operator's avatar; not in [`GLYPHS`].
pub const OPERATOR_GLYPH: char = '♛';

/// The operator's crown pattern: three rows of points and body, a gap, a base.
const OPERATOR_PATTERN: u16 = 0x71FD;

/// The operator's colour (gold, 13.1:1 against the dashboard background).
const OPERATOR_RGB: u32 = 0xffd24a;

const FNV_OFFSET: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

/// The identity of one agent name: a colour, a mirrored 5x5 pattern and a
/// terminal glyph, all derived from a hash of the name. See the
/// [module documentation](self) for the exact algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Avatar {
    hash: u32,
    colour: u8,
    pattern: u16,
    glyph: u8,
    operator: bool,
}

/// FNV-1a over the ASCII-lowercased UTF-8 bytes of `name`.
///
/// # Examples
///
/// ```
/// use mentischat::avatar::name_hash;
/// assert_eq!(name_hash("Vega"), name_hash("vega"));
/// assert_eq!(name_hash(""), 0x811c9dc5);
/// ```
pub fn name_hash(name: &str) -> u32 {
    name.bytes().fold(FNV_OFFSET, |h, b| {
        (h ^ u32::from(b.to_ascii_lowercase())).wrapping_mul(FNV_PRIME)
    })
}

impl Avatar {
    /// The avatar of an ordinary agent called `name` (any case).
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::avatar::Avatar;
    /// let a = Avatar::for_name("Rigel");
    /// assert_eq!(a.colour_index(), 8);
    /// assert_eq!(a.glyph(), '⌘');
    /// assert!(!a.is_operator());
    /// ```
    pub fn for_name(name: &str) -> Self {
        let hash = name_hash(name);
        Self {
            hash,
            colour: (hash & 0xF) as u8,
            pattern: ((hash >> 4) & 0x7FFF) as u16,
            glyph: ((hash >> 19) & 0xF) as u8,
            operator: false,
        }
    }

    /// The operator's fixed avatar, whatever the operator is called.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::avatar::{Avatar, OPERATOR_GLYPH};
    /// assert_eq!(Avatar::operator().glyph(), OPERATOR_GLYPH);
    /// assert!(Avatar::operator().is_operator());
    /// ```
    pub fn operator() -> Self {
        Self {
            hash: 0,
            colour: 0,
            pattern: OPERATOR_PATTERN,
            glyph: 0,
            operator: true,
        }
    }

    /// [`Avatar::operator`] when `is_operator`, else [`Avatar::for_name`].
    pub fn for_member(name: &str, is_operator: bool) -> Self {
        if is_operator {
            Self::operator()
        } else {
            Self::for_name(name)
        }
    }

    /// The 32-bit hash the avatar was derived from (0 for the operator).
    pub fn hash(&self) -> u32 {
        self.hash
    }

    /// Index into [`PALETTE`] (0 for the operator, whose colour is gold).
    pub fn colour_index(&self) -> u8 {
        self.colour
    }

    /// The 15 pattern bits (see the module documentation for the layout).
    pub fn pattern(&self) -> u16 {
        self.pattern
    }

    /// Index into [`GLYPHS`] (0 for the operator, whose glyph is
    /// [`OPERATOR_GLYPH`]).
    pub fn glyph_index(&self) -> u8 {
        self.glyph
    }

    /// Whether this is the operator's fixed avatar.
    pub fn is_operator(&self) -> bool {
        self.operator
    }

    /// The colour as `0xRRGGBB`: the name's colour, or gold for the operator.
    pub fn rgb(&self) -> u32 {
        if self.operator {
            OPERATOR_RGB
        } else {
            PALETTE[usize::from(self.colour)]
        }
    }

    /// The colour as `[r, g, b]`.
    pub fn rgb_bytes(&self) -> [u8; 3] {
        let c = self.rgb();
        [(c >> 16) as u8, (c >> 8) as u8, c as u8]
    }

    /// The tile behind the pixels: each channel of [`Avatar::rgb`] times 38 /
    /// 100, rounded down, as `[r, g, b]`.
    pub fn tile(&self) -> [u8; 3] {
        self.rgb_bytes().map(|c| (u32::from(c) * 38 / 100) as u8)
    }

    /// The terminal glyph.
    pub fn glyph(&self) -> char {
        if self.operator {
            OPERATOR_GLYPH
        } else {
            GLYPHS[usize::from(self.glyph)]
        }
    }

    /// Whether the pixel at `row` and `col` (each 0 to 4) of the 5x5 picture
    /// is set. Columns 3 and 4 mirror columns 1 and 0.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::avatar::Avatar;
    /// let crown = Avatar::operator();
    /// assert!(crown.pixel(0, 0) && !crown.pixel(0, 1) && crown.pixel(0, 4));
    /// assert!(!(0..5).any(|c| crown.pixel(3, c)));
    /// ```
    pub fn pixel(&self, row: usize, col: usize) -> bool {
        let half = if col > 2 { 4 - col } else { col };
        row < 5 && col < 5 && (self.pattern >> (row * 3 + half)) & 1 == 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VECTORS: &str = include_str!("../tests/fixtures/avatar_vectors.json");

    /// Every vector in the shared fixture (also read by the web page's test)
    /// is reproduced exactly: hash, colour, pattern and glyph.
    #[test]
    fn test_avatar_matches_the_shared_vectors() {
        let vectors: serde_json::Value = serde_json::from_str(VECTORS).expect("fixture parses");
        let rows = vectors.as_array().expect("an array");
        assert!(rows.len() >= 8);
        for row in rows {
            let name = row["name"].as_str().expect("name");
            let a = Avatar::for_name(name);
            assert_eq!(u64::from(a.hash()), row["hash"].as_u64().unwrap(), "{name}");
            assert_eq!(u64::from(a.colour_index()), row["colour"].as_u64().unwrap());
            assert_eq!(u64::from(a.pattern()), row["pattern"].as_u64().unwrap());
            assert_eq!(u64::from(a.glyph_index()), row["glyph"].as_u64().unwrap());
        }
    }

    /// ASCII case never changes the avatar; non-ASCII case does (only ASCII
    /// is folded, so every implementation agrees).
    #[test]
    fn test_only_ascii_case_is_folded() {
        assert_eq!(Avatar::for_name("Vega"), Avatar::for_name("vEGa"));
        assert_ne!(Avatar::for_name("Ünïcode"), Avatar::for_name("ÜNÏCODE"));
    }

    /// The operator's avatar is fixed and uses a glyph and colour no hashed
    /// avatar can have.
    #[test]
    fn test_operator_is_distinct_and_fixed() {
        let op = Avatar::for_member("Anything", true);
        assert_eq!(op, Avatar::operator());
        assert!(!GLYPHS.contains(&OPERATOR_GLYPH));
        assert!(!PALETTE.contains(&op.rgb()));
        assert_eq!(Avatar::for_member("Vega", false), Avatar::for_name("Vega"));
    }

    /// The picture is mirrored left to right.
    #[test]
    fn test_pattern_is_mirrored() {
        for n in 0..200 {
            let a = Avatar::for_name(&format!("agent{n}"));
            for r in 0..5 {
                for c in 0..5 {
                    assert_eq!(a.pixel(r, c), a.pixel(r, 4 - c));
                }
            }
        }
        assert!(!Avatar::operator().pixel(5, 0));
    }

    fn luminance(rgb: [u8; 3]) -> f64 {
        let lin = |c: u8| {
            let c = f64::from(c) / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
    }

    fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    /// Every colour (and the operator's gold) reads as text on the dashboard
    /// background (AA, 4.5:1) and its pixels read on its own tile (3:1).
    #[test]
    fn test_palette_meets_contrast_and_is_distinct() {
        let bg = [0x0d, 0x11, 0x17];
        let mut seen = std::collections::HashSet::new();
        let mut all: Vec<Avatar> = (0..16u32)
            .map(|i| Avatar {
                hash: 0,
                colour: i as u8,
                pattern: 0,
                glyph: 0,
                operator: false,
            })
            .collect();
        all.push(Avatar::operator());
        for a in all {
            assert!(contrast(a.rgb_bytes(), bg) >= 4.5, "{:06x}", a.rgb());
            assert!(contrast(a.rgb_bytes(), a.tile()) >= 3.0, "{:06x}", a.rgb());
            assert!(seen.insert(a.rgb()));
        }
    }
}
