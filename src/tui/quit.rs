//! Confirm quitting or updating from the operator console.

use ratatui::{
    crossterm::event::{KeyCode, KeyModifiers},
    layout::{Alignment, Rect},
    style::{Color, Style},
    text::Line,
    widgets::{Block, BorderType, Clear, Paragraph, Wrap},
    Frame,
};

use super::{bold, Dashboard};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Question {
    Quit,
    Update,
}

const EFFECT: &str = "The daemon stops, and agents are disconnected.";

impl Dashboard {
    /// Confirming an update keeps the console live until installation
    /// succeeds. Only a confirmed quit or Ctrl-C ends the view here.
    pub(super) fn answer_quit(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        match code {
            KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => return true,
            KeyCode::Char('y' | 'Y') => {
                if self.question.take() == Some(Question::Update) {
                    if let Some(updates) = &self.updates {
                        updates.apply();
                    }
                    return false;
                }
                return true;
            }
            KeyCode::Char('n' | 'N') | KeyCode::Enter | KeyCode::Esc => self.question = None,
            _ => {}
        }
        false
    }

    /// Draws the question, centred over everything else, while it is open.
    pub(super) fn draw_quit_question(&self, f: &mut Frame) {
        let Some(question) = self.question else {
            return;
        };
        let (title, prompt, effect) = match question {
            Question::Quit => (" Quit ", "Stop mentischat?", EFFECT),
            Question::Update => (
                " Update ",
                "Update and restart?",
                "Back up data, install and restart. Agents disconnect briefly.",
            ),
        };
        let area = f.area();
        let width = 52.min(area.width);
        // A narrow box wraps the sentence, which needs the two extra rows.
        let wraps = effect.len() + 2 > usize::from(width);
        let height = if wraps { 8 } else { 6 }.min(area.height);
        let popup = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let block = Block::bordered()
            .border_type(BorderType::Double)
            .border_style(Style::new().fg(Color::Yellow))
            .title(title);
        let text = vec![
            Line::styled(prompt, bold(Color::Yellow)),
            Line::default(),
            Line::from(effect),
            Line::styled("[y/N]", bold(Color::Reset)),
        ];
        f.render_widget(Clear, popup);
        f.render_widget(
            Paragraph::new(text)
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true })
                .block(block),
            popup,
        );
    }
}
