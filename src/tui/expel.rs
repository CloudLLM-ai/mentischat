//! The question asked before an agent is kicked or banned from a room.

use ratatui::{text::Line, Frame};

use super::{ask, plain, rooms, Dashboard, RoomAction};
use crate::names::AgentName;

/// What the operator asked to do to an agent.
#[derive(Clone, Copy)]
pub(super) enum Verdict {
    Kick,
    Ban,
}

/// The open question. It keeps the room and agent it was asked about, so a
/// roster, room list or selection that moves underneath cannot change the
/// answer's target.
pub(super) struct Expulsion {
    verdict: Verdict,
    room: String,
    agent: String,
    /// What a yes does to the agent.
    effect: String,
    answers: ask::Answers,
}

/// What an agent is to a room, in the last room list.
enum Standing {
    Member,
    /// Invited and not joined.
    Invitee,
    Outsider,
}

/// The words for an agent that a room action needs as a member.
pub(super) fn not_a_member(agent: &str, room: &str) -> String {
    format!("{agent} is not a current member of #{room}")
}

impl Dashboard {
    fn standing(&self, room: &str, agent: &str) -> Standing {
        let found = self
            .rooms
            .iter()
            .find(|r| r.room.eq_ignore_ascii_case(room));
        match found {
            Some(r)
                if r.members
                    .iter()
                    .any(|m| m.agent.eq_ignore_ascii_case(agent)) =>
            {
                Standing::Member
            }
            Some(r) if r.invited.iter().any(|i| i.eq_ignore_ascii_case(agent)) => Standing::Invitee,
            _ => Standing::Outsider,
        }
    }

    /// Ask before kicking or banning `agent`, or say at once why it cannot be
    /// done.
    pub(super) fn ask_expulsion(&mut self, verdict: Verdict, room: String, agent: String) {
        if let Err(why) = AgentName::parse(&agent) {
            self.room_status = Some((false, why.to_string()));
            return;
        }
        if agent.eq_ignore_ascii_case(&self.operator_name()) {
            self.room_status = Some((false, rooms::operator_protected(&agent, &room)));
            return;
        }
        let effect = match (verdict, self.standing(&room, &agent)) {
            (Verdict::Kick, Standing::Member) => format!(
                "{agent} leaves the room and the room is told. It can join again unless the \
                 room is private."
            ),
            (Verdict::Kick, Standing::Invitee) => {
                format!("{agent} has not joined. Its invitation to the room {room} is withdrawn.")
            }
            (Verdict::Kick, Standing::Outsider) => {
                self.room_status = Some((false, not_a_member(&agent, &room)));
                return;
            }
            (Verdict::Ban, Standing::Member) => {
                format!("{agent} leaves the room and cannot join it again until it is unbanned.")
            }
            (Verdict::Ban, Standing::Invitee | Standing::Outsider) => {
                format!("{agent} cannot join the room {room} until it is unbanned.")
            }
        };
        self.room_status = None;
        self.expulsion = Some(Expulsion {
            verdict,
            room,
            agent,
            effect,
            answers: ask::Answers::default(),
        });
    }

    /// Takes the answer to the open question: yes sends the one action it
    /// asked about, no closes it, and no answer leaves it open.
    pub(super) fn answer_expulsion(&mut self, answer: Option<bool>) {
        match answer {
            Some(true) => {
                if let Some(Expulsion {
                    verdict,
                    room,
                    agent,
                    ..
                }) = self.expulsion.take()
                {
                    self.dispatch_room_action(match verdict {
                        Verdict::Kick => RoomAction::KickPeer { room, agent },
                        Verdict::Ban => RoomAction::BanPeer { room, agent },
                    });
                }
            }
            Some(false) => self.expulsion = None,
            None => {}
        }
    }

    pub(super) fn click_expulsion(&mut self, column: u16, row: u16) {
        let answer = self
            .expulsion
            .as_ref()
            .and_then(|asked| asked.answers.at(column, row));
        self.answer_expulsion(answer);
    }

    /// What a yes to the open question is called, while one is open.
    pub(super) fn expulsion_verb(&self) -> Option<&'static str> {
        self.expulsion.as_ref().map(|asked| match asked.verdict {
            Verdict::Kick => "kick",
            Verdict::Ban => "ban",
        })
    }

    /// Draws the question, centred over the view, while it is open.
    pub(super) fn draw_expulsion(&mut self, f: &mut Frame) {
        let Some(asked) = &mut self.expulsion else {
            return;
        };
        let (title, yes, verb) = match asked.verdict {
            Verdict::Kick => (" Kick from room ", " [y] Kick ", "Kick"),
            Verdict::Ban => (" Ban from room ", " [y] Ban ", "Ban"),
        };
        // Inside the two borders.
        let width = usize::from(ask::WIDTH.min(f.area().width).saturating_sub(2));
        let question = format!(
            "{verb} {} from the room {}?",
            plain(&asked.agent),
            plain(&asked.room)
        );
        let mut text = rows(&question, width);
        text.push(Line::default());
        text.extend(rows(&plain(&asked.effect), width));
        // The borders, a blank row and the answers.
        let height = u16::try_from(text.len() + 4).unwrap_or(u16::MAX);
        asked.answers = ask::draw(f, title, yes, text, height);
    }
}

/// `text` broken between words into rows of at most `width` cells, so that the
/// box can be as tall as what it says. A longer word is split. Names are ASCII,
/// so a character is a cell.
fn rows(text: &str, width: usize) -> Vec<Line<'static>> {
    let mut rows: Vec<String> = Vec::new();
    for word in text.split(' ') {
        let letters: Vec<char> = word.chars().collect();
        for (i, piece) in letters.chunks(width.max(1)).enumerate() {
            match rows.last_mut() {
                Some(row) if i == 0 && row.len() + 1 + piece.len() <= width => {
                    row.push(' ');
                    row.extend(piece);
                }
                _ => rows.push(piece.iter().collect()),
            }
        }
    }
    rows.into_iter().map(Line::from).collect()
}
