// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! How each tone looks: the terminal's own two colors, grays between them, and four more that
//! each say one thing. Purple is where the person is and what they chose, green works or is
//! ready, amber runs low or waits, and red is empty or asks for the person.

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

    /// Black or white, whichever is easier to read on this color.
    fn opposite(self) -> Self {
        let (black, white) = (Self([0; 3]), Self([255; 3]));
        if black.contrast(self) >= white.contrast(self) {
            black
        } else {
            white
        }
    }
}

/// Vapor's purple. It says where the person is and what is chosen, and nothing else.
pub const ACCENT: Rgb = Rgb([159, 114, 245]);

/// What works, has passed, or is ready, and what an edit added.
const GREEN: Rgb = Rgb([62, 152, 87]);
/// What runs low, waits, or isn't the default.
const AMBER: Rgb = Rgb([217, 155, 38]);
/// What is empty or refused, or has stopped until the person does something.
const RED: Rgb = Rgb([214, 48, 49]);
/// What an edit removed. It asks for nothing, so it's softer.
const REMOVED: Rgb = Rgb([205, 84, 90]);

/// What small text needs, with a little to spare over the 4.5 of WCAG.
const READABLE: f32 = 4.6;
/// Lines and the empty part of a bar, as a share of the way from the background to the text.
/// Nobody has to read them.
const CHROME: f32 = 0.18;
/// Shades of what has the highlight, and of what the pointer is on or the preview shows.
pub const MARKED: f32 = 0.09;
pub const SHOWN: f32 = 0.045;
/// Shades of a light that passes behind words, from its edge to its middle. Only they move. The
/// words in front keep their color and their weight.
const LIGHT: [f32; 3] = [0.02, 0.035, 0.05];
const _: () = assert!(LIGHT[2] < MARKED, "a light stays weaker than the highlight");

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

    /// Purple, for signs and lines.
    pub fn accent(self) -> Rgb {
        self.apart(ACCENT, READABLE)
    }

    /// The low end gets a quarter of the scale. A yellow-green midpoint keeps
    /// amber and green distinct on both light and dark backgrounds.
    pub(crate) fn remaining(self, percent: f32) -> Rgb {
        const LIME: Rgb = Rgb([157, 191, 72]);
        let color = if percent < 25.0 {
            RED.toward(AMBER, percent / 25.0)
        } else if percent < 50.0 {
            AMBER.toward(LIME, (percent - 25.0) / 25.0)
        } else {
            LIME.toward(GREEN, (percent - 50.0) / 50.0)
        };
        self.apart(color, READABLE)
    }

    /// Red for what failed or has run out.
    pub fn alarm(self) -> Rgb {
        self.apart(RED, READABLE)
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
    /// has to be to have this contrast.
    fn apart(self, color: Rgb, least: f32) -> Rgb {
        let far = self.paper.opposite();
        (0..=20_u8)
            .map(|step| color.toward(far, f32::from(step) / 20.0))
            .find(|c| c.contrast(self.paper) >= least)
            .unwrap_or(far)
    }

    /// The same for words that a light can pass behind. They are readable at its middle as well,
    /// so they never have to change for it. Where no color is, there is no light.
    fn steady(self, color: Rgb) -> Rgb {
        let lit = Self {
            paper: self.shade(LIGHT[2]),
            ..self
        };
        let steady = lit.apart(color, READABLE);
        if steady.contrast(self.paper).min(steady.contrast(lit.paper)) >= READABLE {
            steady
        } else {
            self.apart(color, READABLE)
        }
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

impl Depth {
    /// What the terminal says about itself.
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        if !var("NO_COLOR").is_empty() || var("TERM") == "dumb" {
            Self::None
        } else if var("TERM_PROGRAM") == "rex"
            || matches!(var("COLORTERM").as_str(), "truecolor" | "24bit")
        {
            Self::Full
        } else {
            Self::Few
        }
    }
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
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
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
    /// Whether the sign of something that works moves. Without colors it stands still, too.
    pub fn moves(&self) -> bool {
        self.motion && self.depth != Depth::None
    }

    /// The colors, when shades of them can be shown.
    pub fn shades(&self) -> Option<Colors> {
        self.colors.filter(|_| self.depth == Depth::Full)
    }

    /// Pictures are drawn. They need the colors of the text around them.
    pub fn draws(&self) -> bool {
        self.pictures && self.shades().is_some()
    }

    /// The terminal's own background.
    pub fn paper(&self) -> Paper {
        self.paper_of(|c| c.paper)
    }

    /// The shade behind the heading of the part with the highlight.
    pub fn heading(&self) -> Paper {
        self.paper_of(|c| c.paper.toward(ACCENT, 0.06))
    }

    /// What a row stands on, and how much stronger that is: by [`SHOWN`] under the pointer,
    /// and by [`MARKED`] under the highlight. Red stays red, because it always means that only
    /// the person can get something going again.
    pub fn ground(&self, ground: Ground, stronger: f32) -> Paper {
        self.paper_of(|c| match ground {
            Ground::None => c.shade(stronger),
            Ground::Soft => c.shade(SHOWN + stronger),
            Ground::Alarm => c.paper.toward(c.alarm(), MARKED + stronger),
        })
    }

    /// What selected text stands on. Where the terminal's own text would be hard to read on
    /// this shade, there is none, and [`Paper::selected`] swaps the colors instead.
    pub fn selection(&self) -> Paper {
        self.paper_of(|c| {
            let shade = c.paper.toward(ACCENT, 0.32);
            if c.ink.contrast(shade) >= READABLE {
                shade
            } else {
                c.paper
            }
        })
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
            inks: here.map(|c| Inks {
                colors: c,
                gray: c.gray(),
                quiet: c.quiet(),
                accent: c.accent(),
                good: c.steady(GREEN),
                caution: c.steady(AMBER),
                alarm: c.alarm(),
                removed: c.apart(REMOVED, READABLE),
            }),
        }
    }

    pub fn look(&self, tone: Tone) -> Look {
        self.paper().look(tone)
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
    gray: Rgb,
    quiet: Rgb,
    accent: Rgb,
    good: Rgb,
    caution: Rgb,
    alarm: Rgb,
    removed: Rgb,
}

impl Paper {
    /// A cell without words, when it differs from the terminal's own.
    pub fn fill(&self) -> Option<Look> {
        self.fill.map(|_| self.plain())
    }

    /// How selected words of this tone look, or an empty cell between them.
    pub fn selected(&self, tone: Option<Tone>) -> Look {
        if self.fill.is_none() {
            return Look {
                swap: true,
                ..Look::default()
            };
        }
        let mut look = tone.map_or(self.plain(), |tone| self.look(tone));
        if matches!(tone, Some(Tone::Markdown(_))) {
            look.paper = self.plain().paper;
            look.ink = None;
        }
        look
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

    /// What stands behind these words while a light passes: their own paper, and then each of its
    /// grays. There is no light where the colors are unknown, or where a gray would make the
    /// words hard to read.
    pub(crate) fn light(&self, words: Look) -> Option<[Option<Paint>; 4]> {
        let colors = self.inks?.colors;
        let ink = match words.ink {
            Some(Paint::Rgb(ink)) => ink,
            Some(Paint::Index(_)) => return None,
            None => colors.ink,
        };
        let grays = LIGHT.map(|share| colors.shade(share));
        if grays.iter().any(|gray| gray.contrast(ink) < READABLE) {
            return None;
        }
        let [edge, near, middle] = grays.map(|gray| Some(Paint::Rgb(gray)));
        Some([words.paper, edge, near, middle])
    }

    /// Lines that carry no words, such as the one through a heading, the empty part of a bar,
    /// or the edge of a longer list.
    pub fn line(&self) -> Look {
        match self.inks {
            Some(i) => self.ink(i.colors.shade(CHROME)),
            None => FAINT,
        }
    }

    /// The sign before the highlight, and the line above the part that has it.
    pub fn mark(&self) -> Look {
        Look {
            ink: self.accent().map(|(focus, _)| focus),
            ..self.plain()
        }
    }

    /// The focus color, with whichever of black and white reads better on it.
    fn accent(&self) -> Option<(Paint, Paint)> {
        let rgb = |c: Rgb| (Paint::Rgb(c), Paint::Rgb(c.opposite()));
        match self.depth {
            Depth::None => None,
            // xterm 98 clears 4.5:1 against both black and white.
            Depth::Few => Some((Paint::Index(98), Paint::Index(16))),
            Depth::Full => Some(rgb(self.inks.map_or(ACCENT, |i| i.accent))),
        }
    }

    pub fn look(&self, tone: Tone) -> Look {
        let plain = self.plain();
        // The terminal's own green, yellow, or red, when its background is unknown.
        let own = |index| Look {
            ink: (self.depth != Depth::None).then_some(Paint::Index(index)),
            ..plain
        };
        match (tone, self.inks) {
            (Tone::Text | Tone::Title | Tone::Name, _) => plain,
            (Tone::Remaining(left), Some(i)) => self.ink(i.colors.remaining(f32::from(left))),
            (Tone::Remaining(left), None) => own(match left {
                0..=10 => 1,
                11..=49 => 3,
                _ => 2,
            }),
            (Tone::Project(n), inks) if self.depth == Depth::Full => {
                // Reserve the status colors for the signs. Give the label its
                // own background even on the highlighted row.
                let colors = [
                    Rgb([90, 165, 255]),
                    Rgb([207, 135, 250]),
                    Rgb([47, 193, 194]),
                    Rgb([240, 133, 192]),
                    Rgb([134, 141, 255]),
                    Rgb([68, 192, 242]),
                    Rgb([174, 142, 247]),
                    Rgb([88, 194, 166]),
                ];
                let tint = colors[usize::from(n) % colors.len()];
                // A wrapped client may never request the terminal's colors.
                // The badge supplies both its own foreground and background.
                let colors = inks.map_or(
                    Colors {
                        ink: Rgb([238; 3]),
                        paper: Rgb([20; 3]),
                    },
                    |i| i.colors,
                );
                let paper = colors.paper.toward(tint, 0.14);
                let badge = Colors { paper, ..colors };
                Look {
                    ink: Some(Paint::Rgb(badge.apart(tint, READABLE))),
                    paper: Some(Paint::Rgb(paper)),
                    ..plain
                }
            }
            (Tone::Project(n), _) => own([4, 5, 6][usize::from(n) % 3]),
            (Tone::Match, _) => Look {
                bold: true,
                ..plain
            },
            (Tone::Markdown(mark), inks) => {
                let mut look = Look {
                    bold: mark.bold,
                    italic: mark.italic,
                    underline: mark.link,
                    strike: mark.strike,
                    ..plain
                };
                // Code and PR numbers have a quiet background. Links keep their
                // underline even in a terminal without color or a known palette.
                if let Some(i) = inks {
                    let tint = Rgb([75, 159, 238]);
                    let paper = if mark.pull {
                        i.colors.paper.toward(tint, 0.15)
                    } else if mark.code {
                        i.colors.shade(0.10)
                    } else {
                        i.colors.paper
                    };
                    if mark.link || mark.code {
                        let colors = Colors { paper, ..i.colors };
                        let ink = if mark.link { tint } else { colors.ink };
                        look.ink = Some(Paint::Rgb(colors.apart(ink, READABLE)));
                        if paper != i.colors.paper {
                            look.paper = Some(Paint::Rgb(paper));
                        }
                    }
                } else {
                    look.bold |= mark.code || mark.pull;
                    if mark.link {
                        look.ink = own(6).ink;
                    }
                }
                look
            }
            (Tone::Dim | Tone::Done, Some(i)) => self.ink(i.gray),
            (Tone::Dim | Tone::Done, None) => FAINT,
            (Tone::Quiet, Some(i)) => self.ink(i.quiet),
            (Tone::Removed, Some(i)) => self.ink(i.removed),
            // Without colors, the sign before the words says it.
            (Tone::Quiet | Tone::Added | Tone::Removed, None) => plain,
            (Tone::On, _) => match self.accent() {
                Some((focus, words)) => Look {
                    ink: Some(words),
                    paper: Some(focus),
                    ..plain
                },
                None => Look {
                    swap: true,
                    ..plain
                },
            },
            (Tone::Live, _) => match self.accent() {
                Some((focus, _)) => Look {
                    ink: Some(focus),
                    ..plain
                },
                None => plain,
            },
            (Tone::Spin(_) | Tone::Flow, Some(i)) => self.ink(i.good),
            (Tone::Spin(_) | Tone::Flow, None) => own(2),
            (Tone::Pulse, Some(i)) => self.ink(i.caution),
            (Tone::Pulse, None) => own(3),
            (Tone::Good | Tone::Working | Tone::Added, Some(i)) => self.ink(i.good),
            (Tone::Good | Tone::Working, None) => own(2),
            (Tone::Caution | Tone::Changed | Tone::Soon, Some(i)) => self.ink(i.caution),
            (Tone::Caution | Tone::Changed | Tone::Soon, None) => own(3),
            (Tone::NeedsYou | Tone::Low, Some(i)) => self.ink(i.alarm),
            (Tone::NeedsYou | Tone::Low, None) => Look {
                bold: self.depth == Depth::None,
                ..own(1)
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
    italic: false,
    underline: false,
    strike: false,
    swap: false,
};

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    // [screen.rows] The focus mark and the selected answer share the focus
    // color. Warnings and failures keep their own colors.
    #[test]
    fn focus_is_purple_on_light_and_dark_rows() {
        for (ink, paper) in [([236; 3], [10; 3]), ([24; 3], [255; 3])] {
            let theme = Theme {
                colors: Some(Colors {
                    ink: Rgb(ink),
                    paper: Rgb(paper),
                }),
                ..Theme::default()
            };
            for row in [
                theme.paper(),
                theme.heading(),
                theme.ground(Ground::None, MARKED),
            ] {
                let pill = row.look(Tone::On);
                let Some(Paint::Rgb(focus @ Rgb([r, g, b]))) = row.mark().ink else {
                    panic!()
                };
                assert!(b > r && r > g, "{focus:?}");
                assert_eq!(pill.paper, row.mark().ink);
                for tone in [Tone::Caution, Tone::Low] {
                    let Some(Paint::Rgb(Rgb([r, _, b]))) = row.look(tone).ink else {
                        panic!()
                    };
                    assert!(r > b);
                }
            }
        }
        let few = Theme {
            depth: Depth::Few,
            ..Theme::default()
        };
        assert_eq!(few.paper().mark().ink, Some(Paint::Index(98)));
        for ground in [Rgb([0; 3]), Rgb([255; 3])] {
            assert!(Rgb([135, 95, 215]).contrast(ground) >= 4.5);
        }
        assert_eq!(few.look(Tone::On).paper, few.paper().mark().ink);
    }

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
        let few = Theme {
            depth: Depth::Few,
            ..unknown
        };
        for (theme, focus, black) in [
            (unknown, Paint::Rgb(ACCENT), Paint::Rgb(Rgb([0; 3]))),
            (few, Paint::Index(98), Paint::Index(16)),
        ] {
            let on = theme.look(Tone::On);
            assert_eq!((on.paper, on.ink), (Some(focus), Some(black)));
            assert_eq!(theme.paper().mark().ink, Some(focus));
            // The terminal's own green, yellow, and red fit its background.
            let own = [Tone::Good, Tone::Caution, Tone::Low].map(|tone| theme.look(tone).ink);
            assert_eq!(own, [2, 3, 1].map(|n| Some(Paint::Index(n))));
        }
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
        assert!(none.look(Tone::On).swap);
        // Their signs and words say it alone.
        for tone in [Tone::Good, Tone::Caution, Tone::Working, Tone::Changed] {
            assert_eq!(none.look(tone), Look::default(), "{tone:?}");
        }
        assert_eq!(none.paper().mark(), Look::default());
    }

    #[test]
    fn focus_adapts_to_the_terminal_background() {
        for (ink, paper, focus, words) in [
            ([230; 3], [20; 3], ACCENT, [0; 3]),
            ([28; 3], [255; 3], Rgb([127, 91, 196]), [255; 3]),
            ([200; 3], [0; 3], ACCENT, [0; 3]),
        ] {
            let theme = Theme {
                colors: Some(Colors {
                    ink: Rgb(ink),
                    paper: Rgb(paper),
                }),
                ..Theme::default()
            };
            let on = theme.look(Tone::On);
            assert_eq!(on.paper, Some(Paint::Rgb(focus)), "{paper:?}");
            assert_eq!(on.ink, Some(Paint::Rgb(Rgb(words))), "{paper:?}");
            assert!(focus.contrast(Rgb(paper)) >= READABLE);
            assert!(Rgb(words).contrast(focus) >= 4.5);
        }
        assert!(Rgb([0; 3]).contrast(ACCENT) > 6.0);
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
            // The same on the terminal's own background and on each shade.
            let theme = Theme { colors: Some(colors), ..Theme::default() };
            let grounds = [Ground::None, Ground::Soft, Ground::Alarm].into_iter();
            let grounds = grounds.flat_map(|ground| {
                [0.0, SHOWN, MARKED].map(|stronger| theme.ground(ground, stronger))
            });
            for on in [theme.paper(), theme.heading()].into_iter().chain(grounds) {
                let paper = on.inks.unwrap().colors.paper;
                for tone in [Tone::Dim, Tone::Quiet] {
                    let Some(Paint::Rgb(words)) = on.look(tone).ink else { panic!() };
                    let much = words.contrast(paper);
                    prop_assert!(much >= 4.5 || words == ink, "{tone:?} {much}");
                }
                for tone in [
                    Tone::Remaining(0), Tone::Remaining(25), Tone::Remaining(50), Tone::Remaining(100),
                    Tone::Good, Tone::Working, Tone::Added,
                    Tone::Caution, Tone::Changed,
                    Tone::Low, Tone::NeedsYou, Tone::Removed,
                ] {
                    let Some(Paint::Rgb(words)) = on.look(tone).ink else { panic!() };
                    prop_assert!(words.contrast(paper) >= 4.5, "{tone:?} {words:?}");
                    prop_assert_eq!(on.look(tone).paper, on.fill.map(Paint::Rgb));
                }
                for index in 0..8 {
                    let tag = on.look(Tone::Project(index));
                    let (Some(Paint::Rgb(words)), Some(Paint::Rgb(fill))) = (tag.ink, tag.paper)
                    else { panic!() };
                    prop_assert!(words.contrast(fill) >= 4.5, "{index} {words:?} on {fill:?}");
                }
                // A pill stands out from what is around it, and its words from the pill.
                let pill = on.look(Tone::On);
                let (Some(Paint::Rgb(words)), Some(Paint::Rgb(focus))) = (pill.ink, pill.paper)
                else { panic!() };
                prop_assert!(focus.contrast(paper) >= 4.5, "{focus:?}");
                prop_assert!(words.contrast(focus) >= 4.5, "{words:?} on {focus:?}");
                prop_assert_eq!(on.mark().ink, pill.paper);
                prop_assert_eq!(on.mark().paper, on.fill.map(Paint::Rgb));
            }
            // [screen.select] Selected text has a shade that it can be read on, or its colors
            // swap places.
            let marked = theme.selection();
            for tone in [None, Some(Tone::Text), Some(Tone::Dim)] {
                let look = marked.selected(tone);
                prop_assert_eq!(look.swap, marked.fill.is_none());
                if let Some(shade) = marked.fill {
                    prop_assert!(shade != paper && ink.contrast(shade) >= READABLE);
                    prop_assert_eq!(look.paper, Some(Paint::Rgb(shade)));
                }
            }
        }
    }
}
