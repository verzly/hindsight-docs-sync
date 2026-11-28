use std::io::{self, IsTerminal};

use ratatui::{
    backend::CrosstermBackend,
    layout::Constraint,
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Cell, Row, Table},
    Terminal, TerminalOptions, Viewport,
};

pub struct SourceReport {
    pub name: String,
    pub count: usize,
    pub cached: usize,
    pub download: String,
    pub total: String,
}

/// Render a final inline table after all progress bars have been cleared.
pub fn summary(rows: &[SourceReport], plain: bool) {
    if plain || !io::stderr().is_terminal() {
        return;
    }

    if let Err(error) = render(rows) {
        eprintln!("Summary display unavailable: {error}");
    }
}

fn render(rows: &[SourceReport]) -> io::Result<()> {
    let height = (rows.len() + 4).min(u16::MAX as usize) as u16;
    let backend = CrosstermBackend::new(io::stderr());
    let mut terminal = Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Inline(height),
        },
    )?;

    terminal.draw(|frame| {
        let header = Row::new(["Source", "Docs", "Cached", "Fetch", "Total"]).style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
        let body = rows.iter().map(|row| {
            Row::new(vec![
                Cell::from(row.name.as_str()),
                Cell::from(row.count.to_string()),
                Cell::from(row.cached.to_string()),
                Cell::from(row.download.as_str()),
                Cell::from(row.total.as_str()),
            ])
        });
        let table = Table::new(
            body,
            [
                Constraint::Min(14),
                Constraint::Length(8),
                Constraint::Length(8),
                Constraint::Length(10),
                Constraint::Length(10),
            ],
        )
        .header(header)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Documentation sources "),
        );
        frame.render_widget(table, frame.area());
    })?;
    terminal.show_cursor()?;
    Ok(())
}
