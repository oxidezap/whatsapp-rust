//! Frozen synthetic schedules, seed 20261223. Group rows contain declared size
//! and account indices. Phase headers give warmup and window in milliseconds.
//! Events are id, offset in ms, operation, sender, chat, reference, size and author.

use anyhow::{Context, Result, bail, ensure};
use flate2::read::GzDecoder;
use std::{collections::HashSet, io::Read, time::Duration};

pub struct Plan {
    pub size: usize,
    pub groups: Vec<Group>,
    pub phases: Vec<Phase>,
}

pub struct Group {
    pub size: usize,
    pub members: Vec<usize>,
}

pub struct Phase {
    pub name: String,
    pub warm: Duration,
    pub window: Duration,
    pub events: Vec<Action>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Chat {
    Direct(usize),
    Group(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum File {
    Image,
    Video,
    Document,
}
impl File {
    pub fn len_bytes(self) -> usize {
        match self {
            Self::Image => 100_000,
            Self::Video => 2_000_000,
            Self::Document => 16_000_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Typing,
    Media(File),
    Add,
    Remove,
    Reaction { target: usize, author: usize },
    Quote { target: usize, author: usize },
    Edit { target: usize },
}
#[derive(Clone, Copy, Debug)]
pub struct Action {
    pub id: usize,
    pub at: Duration,
    pub from: usize,
    pub chat: Chat,
    pub kind: Kind,
    pub size: usize,
}
impl Action {
    pub fn message(self) -> bool {
        !matches!(self.kind, Kind::Typing | Kind::Add | Kind::Remove)
    }
    pub fn read(self) -> bool {
        self.id * 7919 % 100 < 30
    }
}

impl Plan {
    pub fn load(size: usize) -> Result<Self> {
        let bytes: &[u8] = match size {
            50 => include_bytes!("../fixtures/50.txt.gz"),
            250 => include_bytes!("../fixtures/250.txt.gz"),
            500 => include_bytes!("../fixtures/500.txt.gz"),
            _ => bail!("expected 50, 250 or 500 accounts"),
        };
        let accounts = size;
        let mut text = String::new();
        GzDecoder::new(bytes).read_to_string(&mut text)?;
        let mut groups: Vec<Group> = Vec::new();
        let mut phases: Vec<Phase> = Vec::new();
        let mut ids = HashSet::new();
        for row in text.lines() {
            let f: Vec<_> = row.split_ascii_whitespace().collect();
            if f.len() == 3 {
                phases.push(Phase {
                    name: f[0].into(),
                    warm: Duration::from_millis(f[1].parse()?),
                    window: Duration::from_millis(f[2].parse()?),
                    events: Vec::new(),
                });
            } else if phases.is_empty() {
                let declared = f[0].parse::<usize>()?;
                let members = f[1..]
                    .iter()
                    .map(|v| v.parse::<usize>())
                    .collect::<Result<Vec<_>, _>>()?;
                ensure!(
                    matches!(declared, 8 | 32 | 256)
                        && members.len() == declared.min(size)
                        && members.iter().all(|&m| m < size)
                        && members.iter().collect::<HashSet<_>>().len() == members.len()
                );
                groups.push(Group {
                    size: declared,
                    members,
                });
            } else {
                let [id, time, op, from, chat, target, length, author] = f[..] else {
                    bail!("bad event row")
                };
                let id = id.parse::<usize>()?;
                let from = from.parse::<usize>()?;
                ensure!(from < size && id > 0 && ids.insert(id));
                let chat = if let Some(g) = chat.strip_prefix('g') {
                    let group = g.parse::<usize>()?;
                    ensure!(groups.get(group).is_some_and(|g| g.members.contains(&from)));
                    Chat::Group(group)
                } else {
                    let to = chat.strip_prefix('d').context("direct chat")?.parse()?;
                    ensure!(to < size && from != to);
                    Chat::Direct(to)
                };
                let target = target.parse()?;
                let size = length.parse::<usize>()?;
                let kind = match op {
                    "D" | "G" => Kind::Text,
                    "T" => Kind::Typing,
                    "A" => Kind::Add,
                    "X" => Kind::Remove,
                    "I" => Kind::Media(File::Image),
                    "V" => Kind::Media(File::Video),
                    "F" => Kind::Media(File::Document),
                    "Q" => Kind::Quote {
                        target,
                        author: author.parse()?,
                    },
                    "R" => Kind::Reaction {
                        target,
                        author: author.parse()?,
                    },
                    "E" => Kind::Edit { target },
                    _ => bail!("unknown operation"),
                };
                let at = Duration::try_from_secs_f64(time.parse::<f64>()? / 1000.)?;
                match kind {
                    Kind::Quote { author, .. } | Kind::Reaction { author, .. } => {
                        ensure!(author < accounts)
                    }
                    Kind::Media(file) => ensure!(
                        size < match file {
                            File::Image => 4,
                            File::Video => 2,
                            File::Document => 1,
                        }
                    ),
                    _ => {}
                }
                let phase = phases.last_mut().context("phase")?;
                ensure!(phase.events.last().is_none_or(|prev| prev.at <= at));
                phase.events.push(Action {
                    id,
                    from,
                    chat,
                    kind,
                    at,
                    size,
                });
            }
        }
        Ok(Self {
            size,
            groups,
            phases,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_contract() -> Result<()> {
        for (n, expected, receipts, files) in [
            (50, [436, 295, 619, 20, 8], [1012, 349, 619, 620, 392], 46),
            (
                250,
                [2160, 1309, 3134, 96, 8],
                [4856, 1747, 3134, 2976, 1992],
                182,
            ),
            (
                500,
                [4320, 2650, 6239, 207, 8],
                [9760, 3640, 6239, 6417, 2040],
                400,
            ),
        ] {
            let plan = Plan::load(n)?;
            let mut cold = HashSet::new();
            let mut texts = HashSet::new();
            assert_eq!(plan.phases.len(), 5);
            assert_eq!(
                plan.phases
                    .iter()
                    .map(|p| p.name.as_str())
                    .collect::<Vec<_>>(),
                ["prime", "mixed", "dm", "group-32", "first-256"]
            );
            for ((p, count), deliveries) in plan.phases.iter().zip(expected).zip(receipts) {
                let mut fanout = 0;
                let mut media = 0;
                let mut measured = 0;
                for &e in &p.events {
                    if e.at >= p.warm && e.message() {
                        measured += 1;
                        fanout += match e.chat {
                            Chat::Direct(_) => 1,
                            Chat::Group(i) => plan.groups[i].members.len() - 1,
                        };
                        media += usize::from(matches!(e.kind, Kind::Media(_)));
                    }
                    if !p.window.is_zero() {
                        assert!(e.at <= p.warm + p.window);
                    }
                    match e.kind {
                        Kind::Text => {
                            texts.insert(e.id);
                        }
                        Kind::Quote { target, author } | Kind::Reaction { target, author } => {
                            assert!(author < n && texts.contains(&target));
                        }
                        Kind::Edit { target } => assert!(texts.contains(&target)),
                        _ => {}
                    }
                    if let Chat::Group(i) = e.chat {
                        if p.name == "first-256" {
                            assert_eq!(plan.groups[i].size, 256);
                            assert!(cold.insert(i));
                        } else {
                            assert!(i < plan.groups.len() - 8);
                        }
                    }
                }
                assert_eq!(measured, count);
                assert_eq!(fanout, deliveries);
                if p.name == "mixed" {
                    assert_eq!(media, files);
                }
            }
            assert_eq!(cold.len(), 8);
        }
        Ok(())
    }
}
