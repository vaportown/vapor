// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Synthetic exchanges and two renderings of the same latency series.
//! Use the shipping controls and painter, changing only the daemon replies.

use super::*;
use vapor_home::pictures::Image;
use vapor_proto::home::replies::{Action, Item, Key as Reference, Page};
use vapor_proto::home::{Comparison, Decision};

pub(super) fn decision() -> Home {
    let mut home = sample::busy();
    let mut need = home.needs.remove(1);
    need.decision = Some(Decision {
        comparison: true,
        original: None,
        requested: false,
    });
    need.from = "Latency chart".into();
    need.text = "Should the chart show the full range?\nThe line shows median latency in both versions.\nRecommendation · Show the range\nConsequence · A shaded band makes spikes visible.\nRevision 5a1b06e008c1".into();
    need.reply = Reply::One {
        answers: ["Line only", "Show the range"]
            .into_iter()
            .enumerate()
            .map(|(i, label)| Answer {
                id: i.to_string(),
                label: label.into(),
                covers: None,
                opens: false,
            })
            .collect(),
    };
    home.needs = vec![need];
    home
}

pub(super) fn respond(screen: &mut Screen, ms: u64) {
    for _ in 0..2 {
        for effect in screen.effects() {
            let Effect::Ask(n, request) = effect else {
                continue;
            };
            let reply = match request {
                HomeRequest::Replies { action } => match action {
                    Action::List { .. } => HomeReply::Replies {
                        page: Box::new(Page {
                            rows: samples(),
                            ..Page::default()
                        }),
                    },
                    Action::Open { key } => {
                        let Some(item) = samples().into_iter().find(|item| item.key == key) else {
                            continue;
                        };
                        HomeReply::Reply {
                            item: Box::new(item),
                        }
                    }
                    Action::Mark { revision, read, .. } => HomeReply::Marked {
                        revision: revision + 1,
                        read,
                    },
                },
                HomeRequest::Compare { .. } => HomeReply::Comparison {
                    images: Box::new(Comparison {
                        before: plot(false),
                        after: plot(true),
                    }),
                },
                _ => continue,
            };
            screen.daemon(FromDaemon::Reply(n, reply), ms);
            screen.frame();
        }
    }
}

fn samples() -> Vec<Item> {
    [
        ("s0","api","Upload checks","Check the daily limit.","Quota passed. The upload finished with 12 MB left."),
        ("s0","api","Upload checks","Can a failed upload resume?","Retries failed. The second attempt lost its offset.\n\n**Reproduction**\n\n1. Pause the upload at 32 MB.\n2. Resume with a different connection.\n\nThe client restarted at zero."),
        ("s1","site","Navigation","Test the menu on a phone.","The back button fits at 320 pixels."),
        ("s2","core","Release notes","What changed since the last tag?","Two fixes shipped for reconnecting after sleep.")
    ].into_iter().enumerate().map(|(i,(session,project,title,prompt,answer))| Item {
        key: Reference {session: session.into(), id: i.to_string()},
        at: sample::NOW - (i as u64 + 1) * 120,
        project: project.into(), title: title.into(), prompt: prompt.into(), answer: answer.into(),
        read: i >= 2, revision: u64::from(i >= 2),
    }).collect()
}

fn plot(band: bool) -> String {
    let image = Image::paint((420, 190), |x, y| {
        let mut layers = vec![(Rgb([21, 28, 44]), 1.0)];
        if !(20.0..400.0).contains(&x) || !(15.0..175.0).contains(&y) {
            return layers;
        }
        let grid = (x - 20.0) % 38.0 < 1.0 || (y - 15.0) % 32.0 < 1.0;
        if grid {
            layers.push((Rgb([57, 72, 100]), 0.65));
        }
        let center = 110.0 - 0.06 * x + 16.0 * (x / 27.0).sin() + 6.0 * (x / 9.0).cos();
        let peak = 55.0 * (-((x - 274.0) / 16.0).powi(2)).exp();
        if band && (center - 14.0 - peak..center + 23.0 + 7.0 * (x / 16.0).sin()).contains(&y) {
            layers.push((Rgb([76, 134, 232]), 0.55));
        }
        layers.push((Rgb([108, 231, 213]), 2.25 - (y - center).abs()));
        layers
    });
    STANDARD.encode(image.png())
}
