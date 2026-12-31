// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Vapor's one screen: a prompt, what needs you, your sessions and missions, and your usage.
//!
//! Each part turns the daemon's state into lines and keys into requests ([`view::Part`]).
//! Only the drawing files know about characters, colors, and pictures, so another host can
//! draw the same lines later. [`link::Link`] is the only way out to the daemon.

pub mod bug;
pub mod link;
pub mod markdown;
pub mod view;
pub mod views;
mod work;

// The screen: what it shows, and what each key does.
pub mod appearance;
pub mod columns;
mod controls;
pub mod cursor;
pub mod fit;
pub mod layout;
pub mod screen;
pub mod select;
pub mod targets;

// The terminal and the loop.
pub mod guard;
pub mod keys;
pub mod run;
pub mod saved;

// The drawing.
pub mod bar;
pub mod curve;
pub mod grid;
pub mod motion;
pub mod paint;
pub mod pictures;
pub mod theme;

pub mod sample;

// The parts, from top to bottom.
pub mod chooser;
mod defaults;
pub mod dictation;
pub mod ends;
pub mod files;
pub mod history;
pub mod names;
pub mod openrouter;
pub mod picker;
mod projects;
pub mod prompt;
pub mod voice;

pub mod queue;

pub mod doing;
pub mod find;
mod fuel;
pub mod sessions;
pub mod tiles;

pub mod missions;

pub mod forecast;
pub mod settings;
pub mod usage;

pub mod first_run;
pub mod guide;
mod helper;
