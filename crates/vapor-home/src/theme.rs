// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! How each tone looks: the terminal's own two colors, grays between them, and one accent.

use crate::view::{Ground, Tone};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rgb(pub [u8; 3]);

impl Rgb {
    /// `rgb:1414/1414/1414`, the way a terminal answers. Each part has one to four digits.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix("rgb")?;
        let mut parts = text
            .strip_prefix('a')
            .unwrap_or(text)
            .strip_prefix(':')?
            .split('/');
        let mut part = || {
            let digits = parts.next().filter(|d| (1..=4).contains(&d.len()))?;
            let most = (1_u32 << (4 * digits.len())) - 1;
            let value = u32::from_str_radix(digits, 16).ok()?;
            u8::try_from((value * 255 + most / 2) / most).ok()
        };
        Some(Self([part()?, part()?, part()?]))
    }

    /// This color, moved toward another one by a share from 0 to 1.
    #[must_use]
    pub fn toward(self, other: Self, share: f32) -> Self {
        let mix = |i: usize| {
            let (from, to) = (f32::from(self.0[i]), f32::from(other.0[i]));
            (from + (to - from) * share.clamp(0.0, 1.0)).round() as u8
        };
        Self([mix(0), mix(1), mix(2)])
    }

    /// How bright it looks, from 0 to 1, as WCAG defines it.
    fn luminance(self) -> f32 {
        let part = |i: usize| {
            let c = f32::from(self.0[i]) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * part(0) + 0.7152 * part(1) + 0.0722 * part(2)
    }

    /// The WCAG contrast ratio, from 1 to 21.
    pub fn contrast(self, other: Self) -> f32 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

/// Vapor's orange. It marks the row with the text cursor or the highlight, and nothing else.
pub const ACCENT: Rgb = Rgb([232, 93, 42]);

/// What an edit added and removed. Both are softer than the red that asks for something.
const GREEN: Rgb = Rgb([62, 152, 87]);
const RED: Rgb = Rgb([205, 84, 90]);

/// What small gray text needs, with a little to spare over the 4.5 of WCAG.
const READABLE: f32 = 4.6;

/// The terminal's own colors for text and background.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Colors {
    pub ink: Rgb,
    pub paper: Rgb,
}

impl Colors {
    /// The softest gray that is still readable. A theme whose own text has less contrast
    /// than that keeps its own color.
    pub fn gray(self) -> Rgb {
        (0..=20_u8)
            .rev()
            .map(|step| self.ink.toward(self.paper, f32::from(step) / 20.0))
            .find(|c| c.contrast(self.paper) >= READABLE)
            .unwrap_or(self.ink)
    }

    /// A shade between the background and the text, for shapes that carry no words.
    pub fn shade(self, share: f32) -> Rgb {
        self.paper.toward(self.ink, share)
    }

    /// Red for what failed or runs out.
    pub fn alarm(self) -> Rgb {
        self.readable(Rgb([214, 48, 49]))
    }

    /// Soft words, or the same gray as other words where the theme has less contrast.
    fn quiet(self) -> Rgb {
        let soft = self.shade(0.7);
        if soft.contrast(self.paper) >= READABLE {
            soft
        } else {
            self.gray()
        }
    }

    /// This color, only as much darker on a light background, or lighter on a dark one, as it
    /// has to be for words.
    fn readable(self, color: Rgb) -> Rgb {
        let far = [Rgb([0; 3]), Rgb([255; 3])]
            .into_iter()
            .max_by(|a, b| a.contrast(self.paper).total_cmp(&b.contrast(self.paper)))
            .unwrap_or(self.ink);
        (0..=20_u8)
            .map(|step| color.toward(far, f32::from(step) / 20.0))
            .find(|c| c.contrast(self.paper) >= READABLE)
            .unwrap_or(far)
    }
}

/// How many colors the terminal can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    /// `NO_COLOR` is set. Weight and reversed text still work.
    None,
    /// The 256 colors of an older terminal.
    Few,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Paint {
    Rgb(Rgb),
    Index(u8),
}

/// How one cell looks. An absent color is the terminal's own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Look {
    pub ink: Option<Paint>,
    pub paper: Option<Paint>,
    pub bold: bool,
    pub faint: bool,
    /// Text and background change places.
    pub swap: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// Unknown until the terminal answers. Everything is readable without them.
    pub colors: Option<Colors>,
    pub depth: Depth,
    /// The terminal said that it shows pictures.
    pub pictures: bool,
    /// Things may move by themselves.
    pub motion: bool,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            colors: None,
            depth: Depth::Full,
            pictures: false,
            motion: false,
        }
    }
}

impl Theme {
    /// The colors, when shades of them can be shown.
    pub fn shades(&self) -> Option<Colors> {
        self.colors.filter(|_| self.depth == Depth::Full)
    }

    /// The terminal's own background.
    pub fn paper(&self) -> Paper {
        self.paper_of(|c| c.paper)
    }

    /// The warm shade behind the heading of the part with the highlight.
    pub fn heading(&self) -> Paper {
        self.paper_of(|c| c.paper.toward(ACCENT, 0.06))
    }

    /// The shade behind the item that the preview shows.
    pub fn shown(&self) -> Paper {
        self.paper_of(|c| c.shade(0.09))
    }

    /// What a row brings to stand on, if it brings something.
    pub fn ground(&self, ground: Ground) -> Option<Paper> {
        match ground {
            Ground::None => None,
            Ground::Soft => Some(self.paper_of(|c| c.shade(0.045))),
            Ground::Alarm => Some(self.paper_of(|c| c.paper.toward(c.alarm(), 0.09))),
        }
    }

    /// The red ground of an item that the preview is about. It gets stronger instead of gray,
    /// because red always means that only the person can get something going again.
    pub fn alarm_shown(&self) -> Paper {
        self.paper_of(|c| c.paper.toward(c.alarm(), 0.16))
    }

    fn paper_of(&self, shade: impl Fn(Colors) -> Rgb) -> Paper {
        let own = self.shades();
        let fill = own
            .map(shade)
            .filter(|fill| own.is_some_and(|c| c.paper != *fill));
        let here = own.map(|c| Colors {
            paper: fill.unwrap_or(c.paper),
            ..c
        });
        Paper {
            depth: self.depth,
            pictures: self.pictures,
            fill,
            inks: here.zip(own).map(|(c, own)| Inks {
                colors: c,
                own: own.paper,
                gray: c.gray(),
                quiet: c.quiet(),
                alarm: c.alarm(),
                added: c.readable(GREEN),
                removed: c.readable(RED),
            }),
        }
    }

    pub fn look(&self, tone: Tone) -> Look {
        self.paper().look(tone)
    }

    /// The mark before the row that has the text cursor or the highlight.
    pub fn mark(&self) -> Look {
        match self.depth {
            Depth::None => Look::default(),
            Depth::Few => Look {
                ink: Some(Paint::Index(202)),
                ..Look::default()
            },
            Depth::Full => ink(ACCENT),
        }
    }

    /// The line at the edge of a longer list. Nobody has to notice it before they look for it.
    pub fn edge(&self) -> Look {
        self.paper().gray(0.2)
    }
}

/// Something that words stand on, and how they look there. The same tone is readable on each,
/// so a gray on a shade is a little further from it. Finding those colors takes a while, so a
/// frame does it once for each paper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Paper {
    depth: Depth,
    pictures: bool,
    /// The shade, unless this is the terminal's own background.
    fill: Option<Rgb>,
    inks: Option<Inks>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Inks {
    /// The terminal's text color, and this paper.
    colors: Colors,
    /// The terminal's own background.
    own: Rgb,
    gray: Rgb,
    quiet: Rgb,
    alarm: Rgb,
    added: Rgb,
    removed: Rgb,
}

impl Paper {
    /// A cell without words, when it differs from the terminal's own.
    pub fn fill(&self) -> Option<Look> {
        self.fill.map(|_| self.plain())
    }

    /// The colors for pictures, when there are any. Shapes take the colors of the text
    /// around them, so nothing is drawn before those are known.
    pub fn art(&self) -> Option<Colors> {
        self.inks.map(|i| i.colors).filter(|_| self.pictures)
    }

    /// The terminal's own text color.
    pub fn plain(&self) -> Look {
        Look {
            paper: self.fill.map(Paint::Rgb),
            ..Look::default()
        }
    }

    fn ink(&self, color: Rgb) -> Look {
        Look {
            ink: Some(Paint::Rgb(color)),
            ..self.plain()
        }
    }

    /// Lines that carry no words, such as the bracket that joins sessions in one tab.
    pub fn line(&self) -> Look {
        self.gray(0.3)
    }

    fn gray(&self, part: f32) -> Look {
        match self.inks {
            Some(i) => self.ink(i.colors.shade(part)),
            None => FAINT,
        }
    }

    pub fn look(&self, tone: Tone) -> Look {
        let plain = self.plain();
        match (tone, self.inks) {
            (Tone::Text | Tone::Title | Tone::Name | Tone::Changed | Tone::Working, _) => plain,
            (Tone::Match, _) => Look {
                bold: true,
                ..plain
            },
            (Tone::Dim | Tone::Done, Some(i)) => self.ink(i.gray),
            (Tone::Dim | Tone::Done, None) => FAINT,
            (Tone::Quiet, Some(i)) => self.ink(i.quiet),
            (Tone::Added, Some(i)) => self.ink(i.added),
            (Tone::Removed, Some(i)) => self.ink(i.removed),
            // Without colors, the sign before the words says it.
            (Tone::Quiet | Tone::Added | Tone::Removed, None) => plain,
            (Tone::On, Some(i)) => Look {
                paper: Some(Paint::Rgb(i.colors.ink)),
                ..self.ink(i.own)
            },
            (Tone::On, None) => Look {
                swap: true,
                ..plain
            },
            (Tone::NeedsYou | Tone::Low, Some(i)) => self.ink(i.alarm),
            (Tone::NeedsYou | Tone::Low, None) if self.depth == Depth::None => Look {
                bold: true,
                ..plain
            },
            (Tone::NeedsYou | Tone::Low, None) => Look {
                ink: Some(Paint::Index(1)),
                ..plain
            },
        }
    }
}

/// Dim words without a color of their own.
const FAINT: Look = Look {
    ink: None,
    paper: None,
    bold: false,
    faint: true,
    swap: false,
};

fn ink(color: Rgb) -> Look {
    Look {
        ink: Some(Paint::Rgb(color)),
        ..Look::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn it_reads_the_forms_that_terminals_send() {
        for (text, color) in [
            ("rgb:1414/1414/1414", [20, 20, 20]),
            ("rgb:ff/80/00", [255, 128, 0]),
            ("rgb:f/0/8", [255, 0, 136]),
            ("rgba:ffff/ffff/0000/ffff", [255, 255, 0]),
        ] {
            assert_eq!(Rgb::parse(text), Some(Rgb(color)), "{text}");
        }
        for text in [
            "",
            "rgb:",
            "rgb:1/2",
            "rgb:12345/0/0",
            "#141414",
            "rgb:g/0/0",
        ] {
            assert_eq!(Rgb::parse(text), None, "{text}");
        }
    }

    #[test]
    fn everything_is_readable_before_the_colors_are_known_and_without_color() {
        let unknown = Theme::default();
        assert!(unknown.look(Tone::Dim).faint);
        assert!(unknown.look(Tone::On).swap);
        let none = Theme {
            colors: Some(Colors {
                ink: Rgb([0; 3]),
                paper: Rgb([255; 3]),
            }),
            depth: Depth::None,
            ..Theme::default()
        };
        for tone in [Tone::Dim, Tone::On, Tone::Low, Tone::Match, Tone::NeedsYou] {
            let look = none.look(tone);
            assert_eq!((look.ink, look.paper), (None, None), "{tone:?}");
            assert_ne!(look, Look::default(), "{tone:?}");
        }
        assert_eq!(none.mark(), Look::default());
    }

    fn any_color() -> impl Strategy<Value = Rgb> {
        any::<[u8; 3]>().prop_map(Rgb)
    }

    proptest! {
        #[test]
        fn words_stay_readable_on_any_background(ink in any_color(), paper in any_color()) {
            let colors = Colors { ink, paper };
            let gray = colors.gray().contrast(paper);
            // A theme that is hard to read by itself isn't made worse.
            prop_assert!(gray >= READABLE || colors.gray() == ink, "{gray}");
            let quiet = colors.quiet().contrast(paper);
            prop_assert!(quiet >= READABLE || colors.quiet() == ink, "{quiet}");
            for color in [colors.alarm(), colors.readable(GREEN), colors.readable(RED)] {
                prop_assert!(color.contrast(paper) >= 4.5, "{color:?}");
            }
            // The same on each shade.
            let theme = Theme { colors: Some(colors), ..Theme::default() };
            let grounds = [Ground::Soft, Ground::Alarm].map(|g| theme.ground(g).unwrap());
            for on in grounds.into_iter().chain([theme.shown(), theme.alarm_shown()]) {
                let paper = on.inks.unwrap().colors.paper;
                let same = [Tone::Dim, Tone::Quiet, Tone::NeedsYou, Tone::Added, Tone::Removed];
                for tone in same {
                    let Some(Paint::Rgb(words)) = on.look(tone).ink else { panic!() };
                    let much = words.contrast(paper);
                    prop_assert!(much >= 4.5 || words == ink, "{tone:?} {much}");
                    prop_assert_eq!(on.look(tone).paper, on.fill.map(Paint::Rgb));
                }
            }
        }
    }
}
