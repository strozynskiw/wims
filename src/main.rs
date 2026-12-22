mod app;
mod job;
mod operations;
mod scanner;
mod storage;
mod ui;

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use crossterm::cursor::Show;
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use app::App;

#[derive(Parser)]
#[command(
    name = "wims",
    version,
    about = "Find large files and folders, inspect disk usage and clean up space"
)]
struct Cli {
    #[arg(default_value = ".")]
    path: PathBuf,
}

fn main() -> io::Result<()> {
    let cli = Cli::parse();
    let scan_path = if cli.path.is_absolute() {
        cli.path
    } else {
        std::env::current_dir()?.join(&cli.path)
    };

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    if let Err(err) = crossterm::execute!(stdout, EnterAlternateScreen, EnableBracketedPaste) {
        let _ = crossterm::execute!(stdout, DisableBracketedPaste, LeaveAlternateScreen);
        disable_raw_mode()?;
        return Err(err);
    }
    let mut cleanup = TerminalCleanup::new();

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new(scan_path);
    let result = run_app(&mut terminal, &mut app);
    let cleanup_result = cleanup.restore(&mut terminal);
    result?;
    cleanup_result
}

fn run_app(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, app: &mut App) -> io::Result<()> {
    let mut dirty = true;
    let mut page = 1;
    let mut visible = true;
    while !app.quit {
        dirty |= app.tick();
        if dirty {
            terminal.draw(|frame| {
                visible = ui::fits(frame.area());
                page = usize::from(frame.area().height.saturating_sub(6)).max(1);
                ui::draw(frame, app);
            })?;
            dirty = false;
        }
        let timeout = if app.filter_job.is_some()
            || app.selection_job.is_some()
            || app.tree_job.is_some()
            || app.top_job.is_some()
            || app.listing_job.is_some()
            || app.clipboard_job.is_some()
        {
            8
        } else if app.busy() {
            50
        } else {
            350
        };
        if event::poll(Duration::from_millis(timeout))? {
            match event::read()? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if visible
                        || key.code == KeyCode::Esc
                        || (key.code == KeyCode::Char('q') && app.dialog.is_none())
                    {
                        app.key(key, page);
                    }
                    dirty = true;
                }
                Event::Paste(text) if visible => {
                    app.paste_text(&text);
                    dirty = true;
                }
                Event::Resize(..) => dirty = true,
                _ => {}
            }
        }
    }
    Ok(())
}

struct TerminalCleanup {
    active: bool,
}

impl TerminalCleanup {
    fn new() -> Self {
        Self { active: true }
    }

    fn restore(&mut self, terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> io::Result<()> {
        if self.active {
            disable_raw_mode()?;
            crossterm::execute!(
                terminal.backend_mut(),
                DisableBracketedPaste,
                LeaveAlternateScreen
            )?;
            terminal.show_cursor()?;
            self.active = false;
        }

        Ok(())
    }
}

impl Drop for TerminalCleanup {
    fn drop(&mut self) {
        if self.active {
            let _ = disable_raw_mode();
            let _ = crossterm::execute!(
                io::stdout(),
                DisableBracketedPaste,
                LeaveAlternateScreen,
                Show
            );
        }
    }
}

#[cfg(test)]
mod tests;
