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
//! 4. **Colour words.** A name that is, as a whole and folded as in step 1,
//!    one of the words of [`COLOUR_WORDS`] takes that word's colour in place
//!    of the palette's: `Teal` is teal and `NEON` is neon green. Everything
//!    else about its avatar (hash, colour index, pattern and glyph) is what
//!    any name gets, and a longer name such as `Redd` or `Red.x` is not a
//!    colour word. `black` is a slate grey, so that it reads on the dark
//!    background.
//! 5. **Drawing.** The web dashboard draws the pattern: a rounded square in
//!    [`Avatar::tile`] with a pixel in [`Avatar::rgb`] wherever the pattern is
//!    set. The terminal cannot draw a pixel grid reliably, so it shows the
//!    glyph in [`Avatar::rgb`] and colours the name the same.
//! 6. **The operator** (the daemon's administrator) is not hashed: it always
//!    gets [`Avatar::operator`], a gold crown pattern and the `♛` glyph, which
//!    no hashed avatar uses, so everyone recognises it.
//!
//! The palette is 16 hues. Each of them and of the colour words is at least
//! 4.5:1 against the dashboard's dark background (`#0D1117`), so the name drawn
//! in that colour meets WCAG AA, and at least 3:1 against its own darkened
//! tile, so the pixels read. The colour words and the operator's gold are also
//! at least 4.5:1 against the dashboard's panels (`#142058`). The test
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

/// The names that are colours, with the colour each takes, as `0xRRGGBB`. See
/// step 4 of the [module documentation](self).
pub const COLOUR_WORDS: [(&str, u32); 26] = [
    ("red", 0xff5a5a),
    ("orange", 0xff9c38),
    ("yellow", 0xfff04a),
    ("green", 0x46d95e),
    ("teal", 0x22cdb8),
    ("blue", 0x4a9bff),
    ("indigo", 0x8480ff),
    ("violet", 0xbd9bff),
    ("purple", 0xd86cf8),
    ("neon", 0x39ff14),
    ("pink", 0xff8ec4),
    ("cyan", 0x3fe0ff),
    ("magenta", 0xff4fd0),
    ("lime", 0xb4f02c),
    ("gold", 0xe0b020),
    ("silver", 0xc8d4e8),
    ("coral", 0xff8468),
    ("amber", 0xffb200),
    ("mint", 0x9ff7cc),
    ("lavender", 0xd9ccff),
    ("olive", 0xa9ac38),
    ("brown", 0xc4895a),
    ("grey", 0xa6a6a6),
    ("gray", 0xa6a6a6),
    ("white", 0xffffff),
    ("black", 0x7c8cb4),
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
    word: Option<u32>,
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
            word: COLOUR_WORDS
                .iter()
                .find(|(word, _)| name.eq_ignore_ascii_case(word))
                .map(|&(_, rgb)| rgb),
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
            word: None,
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

    /// The colour as `0xRRGGBB`: gold for the operator, the word's own colour
    /// for a name in [`COLOUR_WORDS`], else the palette's at
    /// [`Avatar::colour_index`].
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::avatar::{Avatar, PALETTE};
    /// assert_eq!(Avatar::for_name("Teal").rgb(), 0x22cdb8);
    /// let redd = Avatar::for_name("Redd");
    /// assert_eq!(redd.rgb(), PALETTE[usize::from(redd.colour_index())]);
    /// ```
    pub fn rgb(&self) -> u32 {
        if self.operator {
            OPERATOR_RGB
        } else {
            self.word.unwrap_or(PALETTE[usize::from(self.colour)])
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
            assert_eq!(u64::from(a.rgb()), row["rgb"].as_u64().unwrap(), "{name}");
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

    /// Every colour word takes its own colour in any ASCII case, and nothing
    /// but the colour differs from what the hash gives.
    #[test]
    fn test_colour_words_take_their_colour() {
        for (word, rgb) in COLOUR_WORDS {
            let a = Avatar::for_name(word);
            assert_eq!(a.rgb(), rgb, "{word}");
            assert_eq!(a, Avatar::for_name(&word.to_ascii_uppercase()), "{word}");
            assert_eq!(a.hash(), name_hash(word));
            assert_eq!(u32::from(a.colour_index()), a.hash() & 0xF);
            assert_eq!(Avatar::for_member(word, true), Avatar::operator());
        }
        // The Kelvin sign lowercases to `k` outside ASCII; it is not folded.
        for near in ["redd", "red.x", "re", " red", "bluey", "pin\u{212a}"] {
            let a = Avatar::for_name(near);
            assert_eq!(a.rgb(), PALETTE[usize::from(a.colour_index())], "{near}");
        }
    }

    /// Every colour (the palette's, the words' and the operator's gold) reads
    /// as text on the dashboard background (AA, 4.5:1) and its pixels read on
    /// its own tile (3:1); the words and the gold read on a panel too. Only
    /// `grey` and `gray` share a colour.
    #[test]
    fn test_colours_meet_contrast_and_are_distinct() {
        let base = |colour, word| Avatar {
            hash: 0,
            colour,
            pattern: 0,
            glyph: 0,
            word,
            operator: false,
        };
        let mut all: Vec<Avatar> = (0..16).map(|i| base(i, None)).collect();
        all.extend(
            COLOUR_WORDS
                .iter()
                .filter(|(word, _)| *word != "gray")
                .map(|&(_, rgb)| base(0, Some(rgb))),
        );
        all.push(Avatar::operator());
        let mut seen = std::collections::HashSet::new();
        for a in all {
            let page = [0x0d, 0x11, 0x17];
            assert!(contrast(a.rgb_bytes(), page) >= 4.5, "{:06x}", a.rgb());
            if a.is_operator() || a.word.is_some() {
                let panel = [0x14, 0x20, 0x58];
                assert!(contrast(a.rgb_bytes(), panel) >= 4.5, "{:06x}", a.rgb());
            }
            assert!(contrast(a.rgb_bytes(), a.tile()) >= 3.0, "{:06x}", a.rgb());
            assert!(seen.insert(a.rgb()), "{:06x}", a.rgb());
        }
        assert_eq!(
            Avatar::for_name("grey").rgb(),
            Avatar::for_name("gray").rgb()
        );
    }
}
