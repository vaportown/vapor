// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pool marks share the paths in VaporProviderIcon.swift, Vapor Mac v0.14.51.
//! The 40 px masks use the same even-odd fill and view boxes. The Claude and
//! Codex marks come from Lobe Icons (see provider_marks/LobeHub-LICENSE.txt).
//! Tint from the shared theme and cover the underlying two-cell text icon.

use std::{fmt::Write, sync::LazyLock};

use tiny_skia::{Pixmap, PremultipliedColorU8};
use vapor_proto::{ProviderKind, surface};

use crate::graphics::encode_kitty_png;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Mark {
    pub x: u16,
    pub y: u16,
    pub provider: ProviderKind,
    pub selected: bool,
}

const MASKS: [(&[u8], surface::Swatch); 3] = [
    (include_bytes!("provider_marks/claude.png"), surface::CLAUDE),
    (include_bytes!("provider_marks/codex.png"), surface::CODEX),
    (
        include_bytes!("provider_marks/antigravity.png"),
        surface::ANTIGRAVITY,
    ),
];

fn render(index: usize) -> Option<String> {
    let (mask, tint) = MASKS[index / 2];
    let background = if index % 2 == 1 {
        surface::SELECTION
    } else {
        surface::PANEL
    };
    let mut image = Pixmap::decode_png(mask).ok()?;
    for pixel in image.pixels_mut() {
        let a = u16::from(pixel.alpha());
        let channel = |i: usize| -> u8 {
            let fg = u16::from(tint.rgb[i]);
            let bg = u16::from(background.rgb[i]);
            ((a * fg + (255 - a) * bg + 127) / 255) as u8
        };
        *pixel = PremultipliedColorU8::from_rgba(channel(0), channel(1), channel(2), 255)?;
    }
    encode_kitty_png(2 + index as u32, &image, 2, 1).ok()
}

// spec[impl harness.provider.grouping-everywhere]
pub(crate) fn append(out: &mut String, marks: &[Mark]) {
    static ICONS: LazyLock<[Option<String>; 6]> = LazyLock::new(|| std::array::from_fn(render));
    let mut sent = [false; 6];
    for mark in marks {
        let index = match mark.provider {
            ProviderKind::Claude => 0,
            ProviderKind::Codex => 2,
            ProviderKind::Antigravity => 4,
        } + usize::from(mark.selected);
        let Some(transfer) = &ICONS[index] else {
            continue;
        };
        let _ = write!(out, "\x1b[s\x1b[{};{}H", mark.y + 1, mark.x + 1);
        if sent[index] {
            // Place another copy without sending the same PNG again.
            let _ = write!(out, "\x1b_Ga=p,i={},c=2,r=1,q=2;\x1b\\", 2 + index);
        } else {
            out.push_str(transfer);
            sent[index] = true;
        }
        out.push_str("\x1b[u");
    }
}
