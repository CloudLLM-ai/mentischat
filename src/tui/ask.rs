//! The box a yes or no question is asked in: centred, bordered in red, with two
//! answers that take a key or a click.

use ratatui::{
    crossterm::event::KeyCode,
    layout::{Alignment, Rect},
    style::Color,
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph, Wrap},
    Frame,
};

use super::{bold, rect_contains};

/// The box's width where the screen allows it.
pub(super) const WIDTH: u16 = 66;

/// Where the last draw put the two answers.
#[derive(Clone, Copy, Default)]
pub(super) struct Answers {
    yes: Rect,
    no: Rect,
}

impl Answers {
    /// The answer a click on this cell gives: `true` for yes.
    pub(super) fn at(self, column: u16, row: u16) -> Option<bool> {
        if rect_contains(self.yes, column, row) {
            Some(true)
        } else if rect_contains(self.no, column, row) {
            Some(false)
        } else {
            None
        }
    }
}

/// The answer a key gives: `y` or `Y` is yes; `n`, `N` or `Esc` is no.
pub(super) fn answer_for(code: KeyCode) -> Option<bool> {
    match code {
        KeyCode::Char('y' | 'Y') => Some(true),
        KeyCode::Char('n' | 'N') | KeyCode::Esc => Some(false),
        _ => None,
    }
}

/// Draws `text` in a box titled `title`, `height` rows tall where the screen
/// allows it, with `yes` and the cancel answer on its last row.
pub(super) fn draw(
    f: &mut Frame,
    title: &'static str,
    yes: &'static str,
    text: Vec<Line<'_>>,
    height: u16,
) -> Answers {
    let screen = f.area();
    let width = WIDTH.min(screen.width);
    let height = height.min(screen.height);
    let area = Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    );
    let block = Block::bordered()
        .title(title)
        .border_style(bold(Color::Red));
    let inner = block.inner(area);
    f.render_widget(Clear, area);
    f.render_widget(block, area);
    if inner.height == 0 {
        return Answers::default();
    }
    let above = Rect {
        height: inner.height - 1,
        ..inner
    };
    f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), above);
    let y = inner.y + above.height;
    let half = inner.width / 2;
    let answers = Answers {
        yes: Rect::new(inner.x, y, half, 1),
        no: Rect::new(inner.x + half, y, inner.width - half, 1),
    };
    f.render_widget(
        Paragraph::new(Span::styled(yes, bold(Color::Red))).alignment(Alignment::Center),
        answers.yes,
    );
    f.render_widget(
        Paragraph::new(Span::styled(" [n] Cancel ", bold(Color::White)))
            .alignment(Alignment::Center),
        answers.no,
    );
    answers
}
