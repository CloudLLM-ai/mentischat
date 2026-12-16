//! Terminal input for operator messages. A draft always names its destination,
//! even if a refresh removes the selected room or changes its membership.

use super::{bold, plain, secondary, Dashboard, Focus, MainTab, RoomAction, RoomsSubFocus};
use crate::bus::MAX_BODY_BYTES;
use ratatui::{
    crossterm::event::{KeyCode, KeyModifiers},
    layout::{Constraint, Layout, Rect},
    style::Color,
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
    Frame,
};

enum Purpose {
    Post,
    Pause(String),
    Resume(String),
    Revoke(String),
    Search,
}

pub(super) struct Editor {
    purpose: Purpose,
    pub(super) text: String,
    // A byte offset, always on a character boundary.
    cursor: usize,
    pub(super) error: Option<String>,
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
                self.error = None;
            }
            KeyCode::Backspace => {
                self.text.drain(prev..self.cursor);
                self.error = None;
                self.cursor = prev;
            }
            KeyCode::Enter if matches!(self.purpose, Purpose::Post) => self.insert("\n"),
            KeyCode::Char('j')
                if mods.contains(KeyModifiers::CONTROL)
                    && matches!(self.purpose, Purpose::Post) =>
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
        if !matches!(self.purpose, Purpose::Post) && text.trim_end().contains('\n') {
            self.error = Some("Expected one line".into());
            return;
        }
        self.insert(if matches!(self.purpose, Purpose::Post) {
            &text
        } else {
            text.trim_end()
        });
    }

    pub(super) fn draw(&self, f: &mut Frame) {
        let title = match &self.purpose {
            Purpose::Post => return,
            Purpose::Pause(room) => format!("Pause #{room} · optional reason sent to members"),
            Purpose::Resume(room) => format!("Resume #{room}?"),
            Purpose::Revoke(room) => format!("Revoke invite for #{room} · paste token or ID"),
            Purpose::Search => "Filter logs · blank clears".into(),
        };
        let area = f.area();
        let w = area.width.min(98);
        let h = area.height.min(6);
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
            Purpose::Search => "Enter apply · Esc cancel",
            _ => "Enter confirm · Esc cancel",
        };
        let note = self.error.as_ref().map_or_else(
            || Span::styled(hint, secondary()),
            |e| Span::styled(plain(e), bold(Color::Red)),
        );
        f.render_widget(Paragraph::new(note), footer);
        self.draw_text(f, body, true);
    }

    // All offsets are in the original UTF-8 draft. Visual wraps never become
    // newlines in the message. Rendering and hit testing share these rows.
    fn rows(&self, body: Rect) -> (Vec<std::ops::Range<usize>>, usize, usize) {
        let width = usize::from(body.width.max(1));
        let mut rows = Vec::new();
        let (mut start, mut col) = (0, 0);
        for (offset, ch) in self.text.char_indices() {
            if ch == '\n' {
                rows.push(start..offset);
                start = offset + 1;
                col = 0;
                continue;
            }
            let cells = cell_width(ch);
            if col > 0 && col + cells > width {
                rows.push(start..offset);
                start = offset;
                col = 0;
            }
            col += cells;
        }
        rows.push(start..self.text.len());
        if col >= width {
            rows.push(self.text.len()..self.text.len());
        }
        let caret = rows
            .partition_point(|row| row.start <= self.cursor)
            .saturating_sub(1);
        let first = (caret + 1).saturating_sub(usize::from(body.height));
        (rows, caret, first)
    }

    fn draw_text(&self, f: &mut Frame, body: Rect, focused: bool) {
        if body.is_empty() {
            return;
        }
        let (rows, caret, first) = self.rows(body);
        let lines: Vec<_> = rows
            .iter()
            .skip(first)
            .take(body.height.into())
            .map(|row| Line::raw(plain(&self.text[row.clone()])))
            .collect();
        f.render_widget(Paragraph::new(lines), body);
        if focused {
            let column = Span::raw(plain(&self.text[rows[caret].start..self.cursor])).width();
            f.set_cursor_position((
                body.x + (column as u16).min(body.width - 1),
                body.y + (caret - first) as u16,
            ));
        }
    }

    fn position(&mut self, body: Rect, click: Option<(u16, u16)>, down: bool) {
        if body.is_empty() {
            return;
        }
        let (rows, caret, first) = self.rows(body);
        let (target, column) = if let Some((x, y)) = click {
            (first + usize::from(y - body.y), usize::from(x - body.x))
        } else {
            let col = Span::raw(plain(&self.text[rows[caret].start..self.cursor])).width();
            (
                if down {
                    caret + 1
                } else {
                    caret.saturating_sub(1)
                },
                col,
            )
        };
        let Some(row) = rows.get(target) else {
            if click.is_some() {
                self.cursor = self.text.len();
            }
            return;
        };
        self.cursor = row.start;
        let mut col = 0;
        for ch in self.text[row.clone()].chars() {
            col += cell_width(ch);
            if col > column {
                break;
            }
            self.cursor += ch.len_utf8();
        }
        // A soft wrap shares its end offset with the next row.
        if rows
            .get(target + 1)
            .is_some_and(|next| next.start == self.cursor)
        {
            self.cursor = self.text[..self.cursor]
                .char_indices()
                .next_back()
                .map_or(0, |(i, _)| i);
        }
    }
}

fn cell_width(ch: char) -> usize {
    if ch.is_ascii() || ch.is_control() {
        return 1;
    }
    Span::raw(plain(ch.encode_utf8(&mut [0; 4]))).width()
}

fn input_body(area: Rect) -> Rect {
    if area.height >= 3 {
        Block::bordered().inner(area)
    } else {
        area
    }
}

impl Dashboard {
    pub(super) fn posting_room(&self) -> Option<&str> {
        let room = self.rooms.get(self.selected_room_index()?)?;
        (room.signed
            && !room.encrypted
            && self.is_operator_member(room)
            && (!room.paused || self.is_operator_admin(room)))
        .then_some(room.room.as_str())
    }

    pub(super) fn composing(&self) -> bool {
        self.main_tab == MainTab::Rooms
            && self.focus == Focus::Logs
            && self.rooms_subfocus == RoomsSubFocus::Composer
    }

    pub(super) fn focus_composer(&mut self) -> bool {
        let Some(room) = self.posting_room().map(str::to_owned) else {
            return false;
        };
        self.last_invite_token = None;
        self.focus = Focus::Logs;
        self.rooms_subfocus = RoomsSubFocus::Composer;
        self.drafts
            .entry(room)
            .or_insert_with(|| Editor::new(Purpose::Post, String::new()));
        true
    }

    pub(super) fn click_composer(&mut self, column: u16, row: u16) {
        let body = input_body(self.composer_area);
        if self.focus_composer() && super::rect_contains(body, column, row) {
            if let Some(draft) = self
                .selected_room
                .as_ref()
                .and_then(|name| self.drafts.get_mut(name))
            {
                draft.position(body, Some((column, row)), false);
            }
        }
    }

    pub(super) fn draw_composer(&self, f: &mut Frame, area: Rect, room: &str) {
        if area.is_empty() {
            return;
        }
        let focused = self.composing();
        let style = if focused {
            bold(Color::Cyan)
        } else {
            secondary()
        };
        let title = format!(
            " Message #{} as {} ",
            plain(room),
            plain(&self.operator_name())
        );
        let body = input_body(area);
        if area.height >= 3 {
            let block = Block::bordered().border_style(style).title(title.as_str());
            f.render_widget(block, area);
        }
        if let Some(draft) = self
            .drafts
            .get(room)
            .filter(|d| focused || !d.text.is_empty())
        {
            draft.draw_text(f, body, focused);
        } else {
            let hint = if area.height >= 3 {
                "Click or Tab to type"
            } else {
                &title
            };
            f.render_widget(Paragraph::new(Span::styled(hint, style)), body);
        }
    }

    pub(super) fn compose_key(&mut self, key: KeyCode, mods: KeyModifiers) {
        let Some(room) = self.selected_room.clone() else {
            return;
        };
        let Some(editor) = self.drafts.get_mut(&room) else {
            return;
        };
        if key == KeyCode::Esc {
            self.rooms_subfocus = RoomsSubFocus::Messages;
            return;
        }
        if matches!(key, KeyCode::Up | KeyCode::Down) {
            editor.position(input_body(self.composer_area), None, key == KeyCode::Down);
            return;
        }
        if key != KeyCode::Enter || mods.contains(KeyModifiers::SHIFT) {
            editor.edit(key, mods);
            self.room_status = None;
            return;
        }
        if editor.text.trim().is_empty() || editor.error.is_some() {
            return;
        }
        let text = editor.text.clone();
        if self.posting_room() != Some(room.as_str()) {
            return;
        }
        self.dispatch_room_action(RoomAction::SendMessage {
            room: room.clone(),
            text,
        });
        if matches!(self.room_status, Some((true, _))) {
            self.drafts
                .insert(room, Editor::new(Purpose::Post, String::new()));
            self.room_msg_scroll = 0;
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
            Purpose::Post => return,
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
        } else if matches!(editor.purpose, Purpose::Revoke(_)) {
            self.last_invite_token = None;
        }
    }
}
