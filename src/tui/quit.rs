//! The question asked before the view stops the daemon.

use ratatui::{
    crossterm::event::{KeyCode, KeyModifiers},
    layout::{Alignment, Rect},
    style::{Color, Style},
    text::Line,
    widgets::{Block, BorderType, Clear, Paragraph, Wrap},
    Frame,
};

use super::{bold, Dashboard};

const EFFECT: &str = "The daemon stops, and agents are disconnected.";

impl Dashboard {
    /// Takes a key while the question is open. Returns `true` when the view
    /// should end: `y` or `Y`, or `Ctrl-C`. `n`, `N`, `Enter` and `Esc` close
    /// the question; any other key does nothing.
    pub(super) fn answer_quit(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        match code {
            KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => return true,
            KeyCode::Char('y' | 'Y') => {
                self.confirm_quit = false;
                return true;
            }
            KeyCode::Char('n' | 'N') | KeyCode::Enter | KeyCode::Esc => self.confirm_quit = false,
            _ => {}
        }
        false
    }

    /// Draws the question, centred over everything else, while it is open.
    pub(super) fn draw_quit_question(&self, f: &mut Frame) {
        if !self.confirm_quit {
            return;
        }
        let area = f.area();
        let width = 52.min(area.width);
        // A narrow box wraps the sentence, which needs the two extra rows.
        let wraps = EFFECT.len() + 2 > usize::from(width);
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
            .title(" Quit ");
        let text = vec![
            Line::styled("Stop mentischat?", bold(Color::Yellow)),
            Line::default(),
            Line::from(EFFECT),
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
