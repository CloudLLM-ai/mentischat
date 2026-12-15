//! Terminal input for operator messages. A draft always names its destination,
//! even if a refresh removes the selected room or changes its membership.

use super::{bold, plain, secondary, Dashboard, RoomAction};
use crate::bus::MAX_BODY_BYTES;
use ratatui::{
    crossterm::event::{KeyCode, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
    Frame,
};

enum Purpose {
    Post(String),
    Pause(String),
    Resume(String),
    Revoke(String),
    Search,
}

pub(super) struct Editor {
    purpose: Purpose,
    text: String,
    // A byte offset, always on a character boundary.
    cursor: usize,
    error: Option<String>,
}

impl Editor {
    fn new(purpose: Purpose, text: String) -> Self {
        Self {
            purpose,
            cursor: text.len(),
            text,
            error: None,
        }
    }

    pub(super) fn insert(&mut self, text: &str) {
        if self.text.len().saturating_add(text.len()) > MAX_BODY_BYTES {
            self.error = Some(format!(
                "Input exceeds {MAX_BODY_BYTES} bytes. Nothing inserted."
            ));
            return;
        }
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        self.error = None;
    }

    fn edit(&mut self, key: KeyCode, mods: KeyModifiers) {
        let prev = self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        let next = self.cursor
            + self.text[self.cursor..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        match key {
            KeyCode::Char('u') if mods.contains(KeyModifiers::CONTROL) => {
                self.text.clear();
                self.cursor = 0;
                self.error = None;
            }
            KeyCode::Left => self.cursor = prev,
            KeyCode::Right => self.cursor = next,
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            KeyCode::Delete => {
                self.text.drain(self.cursor..next);
            }
            KeyCode::Backspace => {
                self.text.drain(prev..self.cursor);
                self.cursor = prev;
            }
            KeyCode::Enter if matches!(self.purpose, Purpose::Post(_)) => self.insert("\n"),
            KeyCode::Char('j')
                if mods.contains(KeyModifiers::CONTROL)
                    && matches!(self.purpose, Purpose::Post(_)) =>
            {
                self.insert("\n")
            }
            KeyCode::Char(ch)
                if !ch.is_control()
                    && !mods.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.insert(ch.encode_utf8(&mut [0; 4]))
            }
            _ => {}
        }
    }

    pub(super) fn paste(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        if !matches!(self.purpose, Purpose::Post(_)) && text.trim_end().contains('\n') {
            self.error = Some("Expected one line".into());
            return;
        }
        self.insert(if matches!(self.purpose, Purpose::Post(_)) {
            &text
        } else {
            text.trim_end()
        });
    }

    pub(super) fn draw(&self, f: &mut Frame, operator: &str) {
        let title = match &self.purpose {
            Purpose::Post(room) => format!("Message #{room} as {operator}"),
            Purpose::Pause(room) => format!("Pause #{room} · optional reason sent to members"),
            Purpose::Resume(room) => format!("Resume #{room}?"),
            Purpose::Revoke(room) => format!("Revoke invite for #{room} · paste token or ID"),
            Purpose::Search => "Filter logs · blank clears".into(),
        };
        let area = f.area();
        let w = area.width.min(98);
        let h = area
            .height
            .min(if matches!(self.purpose, Purpose::Post(_)) {
                10
            } else {
                6
            });
        let popup = Rect::new(
            area.x + (area.width - w) / 2,
            area.y + (area.height - h) / 2,
            w,
            h,
        );
        let block = Block::bordered()
            .border_style(bold(Color::Cyan))
            .title(format!(" {} ", plain(&title)));
        let inner = block.inner(popup);
        f.render_widget(Clear, popup);
        f.render_widget(block, popup);
        let [body, footer] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(inner);
        let hint = match &self.purpose {
            Purpose::Post(_) => "Enter send · Ctrl+J newline · Esc cancel",
            Purpose::Search => "Enter apply · Esc cancel",
            _ => "Enter confirm · Esc cancel",
        };
        let note = self.error.as_ref().map_or_else(
            || Span::styled(hint, secondary()),
            |e| Span::styled(plain(e), bold(Color::Red)),
        );
        f.render_widget(Paragraph::new(note), footer);
        if body.is_empty() {
            return;
        }
        // Wrap by terminal cells, including wide glyphs. Keep the insertion point
        // visible when a paste is longer than the editor.
        let mut line = Line::default();
        let mut lines = Vec::new();
        let mut column = 0;
        let mut caret = 0;
        for (part, cursor) in [
            (&self.text[..self.cursor], false),
            ("█", true),
            (&self.text[self.cursor..], false),
        ] {
            for (i, segment) in part.split('\n').enumerate() {
                if i > 0 {
                    lines.push(std::mem::take(&mut line));
                    column = 0;
                }
                let safe = plain(segment);
                let mut start = 0;
                for (offset, ch) in safe.char_indices() {
                    let mut buf = [0; 4];
                    let width = Span::raw(&*ch.encode_utf8(&mut buf)).width();
                    if column + width > usize::from(body.width) {
                        if start < offset {
                            line.push_span(safe[start..offset].to_owned());
                        }
                        start = offset;
                        lines.push(std::mem::take(&mut line));
                        column = 0;
                    }
                    column += width;
                }
                if cursor {
                    caret = lines.len();
                }
                let style = if cursor {
                    bold(Color::Yellow)
                } else {
                    Style::default()
                };
                line.push_span(Span::styled(safe[start..].to_owned(), style));
            }
        }
        lines.push(line);
        let first = (caret + 1).saturating_sub(usize::from(body.height));
        f.render_widget(Paragraph::new(lines.split_off(first)), body);
    }
}

impl Dashboard {
    fn posting_room(&self) -> Result<String, String> {
        let r = self
            .selected_room_index()
            .and_then(|i| self.rooms.get(i))
            .ok_or("Select a room first")?;
        if !r.signed {
            return Err("Cannot sign a post in an unsigned room".into());
        }
        if r.encrypted {
            return Err("Post from an MLS client in encrypted rooms".into());
        }
        if !self.is_operator_member(r) {
            return Err(self.view_only_hint(r));
        }
        if r.paused && !self.is_operator_admin(r) {
            return Err("Room paused. Only admins can post.".into());
        }
        Ok(r.room.clone())
    }

    pub(super) fn open_message(&mut self) {
        self.last_invite_token = None;
        match self.posting_room() {
            Ok(room) => self.editor = Some(Editor::new(Purpose::Post(room), String::new())),
            Err(e) => self.room_status = Some((false, e)),
        }
    }

    pub(super) fn open_pause(&mut self) {
        self.last_invite_token = None;
        if let Some(room) = self.require_admin_selected_room(true) {
            let paused = self
                .selected_room_index()
                .is_some_and(|i| self.rooms[i].paused);
            self.editor = Some(Editor::new(
                if paused {
                    Purpose::Resume(room)
                } else {
                    Purpose::Pause(room)
                },
                String::new(),
            ));
        }
    }

    pub(super) fn open_revoke_token(&mut self) {
        if let Some(room) = self.require_manageable_selected_room() {
            let token = self
                .last_invite_token
                .as_ref()
                .filter(|(r, _)| r.eq_ignore_ascii_case(&room))
                .map(|(_, t)| t.clone())
                .unwrap_or_default();
            self.editor = Some(Editor::new(Purpose::Revoke(room), token));
        }
    }

    pub(super) fn search_logs(&mut self) {
        self.editor = Some(Editor::new(Purpose::Search, self.log_filter.clone()));
    }

    pub(super) fn edit_input(&mut self, key: KeyCode, mods: KeyModifiers) {
        let Some(mut editor) = self.editor.take() else {
            return;
        };
        if key == KeyCode::Esc {
            return;
        }
        if key != KeyCode::Enter || mods.contains(KeyModifiers::SHIFT) {
            if !matches!(editor.purpose, Purpose::Resume(_)) {
                editor.edit(key, mods);
            }
            self.editor = Some(editor);
            return;
        }
        let action = match &editor.purpose {
            Purpose::Search => {
                self.log_filter = editor.text.trim().to_owned();
                self.refilter_logs();
                return;
            }
            Purpose::Post(room) => {
                let error = match self.posting_room() {
                    Ok(name) if name != *room => {
                        Some("Room changed. Cancel and select the destination again.".into())
                    }
                    Err(e) => Some(e),
                    _ if editor.text.trim().is_empty() => Some("Enter a message".into()),
                    _ => None,
                };
                if let Some(e) = error {
                    editor.error = Some(e);
                    self.editor = Some(editor);
                    return;
                }
                RoomAction::SendMessage {
                    room: room.clone(),
                    text: editor.text.clone(),
                }
            }
            Purpose::Pause(room) => RoomAction::PauseRoom {
                room: room.clone(),
                reason: editor.text.trim().to_owned(),
            },
            Purpose::Resume(room) => RoomAction::ResumeRoom { room: room.clone() },
            Purpose::Revoke(room) => RoomAction::RevokeToken {
                room: room.clone(),
                token: editor.text.trim().to_owned(),
            },
        };
        self.dispatch_room_action(action);
        if let Some((false, err)) = &self.room_status {
            editor.error = Some(err.clone());
            self.editor = Some(editor);
        } else if matches!(editor.purpose, Purpose::Post(_)) {
            self.room_msg_scroll = 0;
        } else if matches!(editor.purpose, Purpose::Revoke(_)) {
            self.last_invite_token = None;
        }
    }
}
