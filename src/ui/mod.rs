mod dialogs;
mod duplicates;
mod top_files;
mod tree_view;

use std::path::MAIN_SEPARATOR_STR;
use std::sync::atomic::Ordering::Relaxed;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Dialog, Prompt, Tab};
use crate::operations::{Transfer, name};
use crate::scanner::{Entry, Kind, Sort, format_size};

const BASE: Color = Color::Rgb(21, 28, 35);
const PANEL: Color = Color::Rgb(32, 43, 53);
const TEXT: Color = Color::Rgb(228, 235, 239);
const MUTED: Color = Color::Rgb(163, 183, 197);
const ACCENT: Color = Color::Rgb(139, 226, 190);
const FOLDER: Color = Color::Rgb(152, 202, 249);
const PICK: Color = Color::Rgb(43, 77, 83);
const GOLD: Color = Color::Rgb(248, 203, 121);
const ERROR: Color = Color::Rgb(255, 151, 145);
const BOTH_SIZES_WIDTH: usize = 53;

fn clean(text: &str) -> String {
    text.chars()
        .map(|ch| if ch.is_control() { '�' } else { ch })
        .collect()
}

// Truncate at grapheme boundaries, retaining extensions and path endings.
fn shorten(text: &str, width: usize) -> String {
    let text = clean(text);
    if text.width() <= width {
        return text;
    }
    if width == 0 {
        return String::new();
    }
    let mut left = String::new();
    let mut right = String::new();
    let mut used = 1;
    for ch in text.graphemes(true) {
        if used + ch.width() > width / 2 {
            break;
        }
        left.push_str(ch);
        used += ch.width();
    }
    for ch in text.graphemes(true).rev() {
        if used + ch.width() > width {
            break;
        }
        right.insert_str(0, ch);
        used += ch.width();
    }
    format!("{left}…{right}")
}

fn fit(text: &str, width: usize) -> String {
    let text = shorten(text, width);
    let padding = width.saturating_sub(text.width());
    text + &" ".repeat(padding)
}

fn row(area: Rect, index: usize) -> Rect {
    Rect::new(area.x, area.y.saturating_add(index as u16), area.width, 1)
}

fn paint(f: &mut Frame, area: Rect, line: impl Into<Line<'static>>, bg: Color) {
    f.render_widget(
        Paragraph::new(line.into()).style(Style::new().fg(TEXT).bg(bg)),
        area,
    );
}

fn render_item(
    f: &mut Frame,
    area: Rect,
    selected: bool,
    marked: bool,
    mut cells: Vec<Span<'static>>,
) {
    let cursor = if selected { " ›" } else { "  " };
    let mark = if marked { "● " } else { "  " };
    cells.insert(
        0,
        Span::styled(
            format!("{cursor}{mark}"),
            Style::new().fg(if marked { GOLD } else { ACCENT }).bold(),
        ),
    );
    let line = Line::from(cells);
    if selected {
        paint(f, area, line.bold(), PICK);
    } else {
        paint(f, area, line, BASE);
    }
}

pub fn fits(area: Rect) -> bool {
    area.height >= 7 && area.width >= 32
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    f.buffer_mut()
        .set_style(area, Style::new().bg(BASE).fg(TEXT));
    if !fits(area) {
        f.render_widget(Paragraph::new("Enlarge terminal to 32×7"), area);
        return;
    }
    let height = area.height as usize;
    header(f, app, row(area, 0), row(area, 1));
    let body = Rect::new(0, 2, area.width, area.height - 5);
    if app.listing.is_none() {
        empty(
            f,
            body,
            if app.listing_job.is_some() {
                "Reading folder…"
            } else {
                "Folder unavailable   ·   r Retry   L Go to path"
            },
        );
    } else if app.tab == Tab::Files && app.rows.is_empty() && app.filter_job.is_some() {
        empty(f, body, "Finding matches…");
    } else if app.tab == Tab::Files {
        files(f, app, body);
    } else if app.scan.is_none() || (app.tab == Tab::Duplicates && app.duplicates.is_none()) {
        let msg = if let Some(reason) = &app.stopped {
            format!("{reason}   ·   r Retry")
        } else if app.scan.is_some() {
            "Checking files of the same size…".into()
        } else {
            "Measuring folders…   ·   1 Browse files".into()
        };
        empty(f, body, &msg);
    } else {
        match app.tab {
            Tab::Tree => tree_view::draw(f, app, body),
            Tab::TopFiles => top_files::draw(f, app, body),
            Tab::Duplicates => duplicates::draw(f, app, body),
            Tab::Files => {}
        }
    }
    details(f, app, row(area, height - 3));
    status(f, app, row(area, height - 2));
    shortcuts(f, app, row(area, height - 1));
    dialogs::draw(f, app);
}

fn header(f: &mut Frame, app: &App, bar: Rect, path: Rect) {
    let w = bar.width as usize;
    let mut tabs = vec![" WIMS ".bold().fg(BASE).bg(ACCENT)];
    for (index, tab) in Tab::ALL.iter().enumerate() {
        let title = if w >= 54 {
            format!(" {} {} ", index + 1, tab.title())
        } else if w >= 40 {
            format!(" {} ", tab.title())
        } else {
            format!(" {} ", ["Files", "Tree", "Top", "Dups"][index])
        };
        let span = Span::raw(title);
        tabs.push(if *tab == app.tab {
            span.fg(ACCENT).bold().underlined()
        } else {
            span.fg(MUTED)
        });
    }
    let mut line = Line::from(tabs);
    let issues = app.issue_count();
    let free = app
        .listing
        .as_ref()
        .and_then(|l| l.free)
        .map(|bytes| format!(" {} free ", format_size(bytes)))
        .unwrap_or_default();
    let warning = if issues > 0 {
        format!(" ! {issues} skipped ")
    } else {
        String::new()
    };
    let space = w.saturating_sub(line.width());
    let free = if warning.width() + free.width() <= space {
        free
    } else {
        String::new()
    };
    if warning.width() + free.width() <= space {
        line.push_span(" ".repeat(space - warning.width() - free.width()));
        line.push_span(warning.fg(GOLD));
        line.push_span(free.fg(ACCENT));
    }
    paint(f, bar, line, PANEL);

    let quantity =
        |count: usize, unit: &str| format!("{count} {unit}{}", if count == 1 { "" } else { "s" });
    let summary = match app.tab {
        Tab::Files
            if !app.filter.is_empty()
                && (app.filter_job.is_some() || app.listing_job.is_some()) =>
        {
            format!(" /{}  ·  searching… ", shorten(&app.filter, w / 4))
        }
        Tab::Files if !app.filter.is_empty() => format!(
            " /{}  ·  {} matches ",
            shorten(&app.filter, w / 4),
            app.rows.len()
        ),
        Tab::Files => {
            let total = app
                .scan
                .as_ref()
                .and_then(|s| s.current())
                .map(|root| {
                    let prefix = if root.partial { "≥" } else { "" };
                    if app.sort == Sort::Allocated {
                        format!("  ·  {prefix}{} on disk", allocation(root.allocated))
                    } else {
                        format!("  ·  {prefix}{} total", format_size(root.size))
                    }
                })
                .unwrap_or_default();
            format!(
                " {}{}{} ",
                quantity(app.rows.len(), "item"),
                if app.hidden { "" } else { " visible" },
                total
            )
        }
        Tab::Duplicates if app.duplicates.is_some() => app
            .duplicates
            .as_ref()
            .map(|d| {
                format!(
                    " {}  ·  ~{} extra ",
                    quantity(d.groups.len(), "group"),
                    format_size(d.savings)
                )
            })
            .unwrap_or_default(),
        _ => app
            .scan
            .as_ref()
            .map(|s| {
                let root = s.current();
                let bytes = root.map_or_else(
                    || s.files.first().and_then(|e| e.allocated),
                    |dir| dir.allocated,
                );
                let prefix = if root.is_some_and(|d| d.partial) {
                    "≥"
                } else {
                    ""
                };
                format!(
                    " {}  ·  {prefix}{} on disk ",
                    quantity(root.map_or(s.files.len(), |d| d.count), "file"),
                    allocation(bytes)
                )
            })
            .unwrap_or_default(),
    };
    let summary = shorten(&summary, w.saturating_sub(14));
    let label = fit(
        &app.path.to_string_lossy(),
        w.saturating_sub(summary.width() + 2),
    );
    paint(
        f,
        path,
        Line::from(vec!["  ".into(), label.bold(), summary.fg(MUTED)]),
        BASE,
    );
}

fn empty(f: &mut Frame, area: Rect, message: &str) {
    let line = format!(
        "  {}",
        shorten(message, area.width.saturating_sub(4) as usize)
    );
    paint(
        f,
        row(area, (area.height / 3) as usize),
        line.fg(MUTED),
        BASE,
    );
}

fn date(entry: &Entry) -> String {
    entry
        .local_modified
        .map(|time| time.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "—".into())
}

fn allocation(bytes: Option<u64>) -> String {
    bytes.map(format_size).unwrap_or_else(|| "—".into())
}

fn size_cell(bytes: u64, visible: bool) -> Span<'static> {
    if visible {
        format!("{:>11}  ", format_size(bytes)).fg(MUTED)
    } else {
        Span::raw("")
    }
}

fn share_cells(
    cells: &mut Vec<Span<'static>>,
    bytes: Option<u64>,
    total: Option<u64>,
    width: usize,
) {
    let fraction = bytes
        .zip(total)
        .filter(|(_, t)| *t > 0)
        .map(|(b, t)| (b as f64 / t as f64).min(1.0));
    if width > 7 {
        let filled = (fraction.unwrap_or_default() * 10.0).round() as usize;
        cells.push("━".repeat(filled).fg(ACCENT));
        cells.push("─".repeat(10 - filled).fg(MUTED));
    }
    let pct = match fraction {
        Some(x) if x > 0.0 && x < 0.01 => "<1%".into(),
        Some(x) => format!("{:.0}%", x * 100.0),
        None => "—".into(),
    };
    cells.push(format!("{pct:>5}  ").fg(MUTED));
}

fn files(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(listing) = &app.listing else { return };
    let w = area.width as usize;
    let both = w >= BOTH_SIZES_WIDTH;
    let by_disk = app.sort == Sort::Allocated;
    let modified = if w >= 102 || (app.sort == Sort::Modified && w >= 70) {
        18
    } else {
        0
    };
    let share = if w >= 74 + modified {
        17
    } else if w >= 62 + modified {
        7
    } else {
        0
    };
    let title = w - 4 - 13 - if both { 13 } else { 0 } - modified - share;
    let name_label = match app.sort {
        Sort::Name => "Name ↑",
        Sort::Modified if modified == 0 => "Name · Date ↓",
        _ => "Name",
    };
    let mut headings = vec![format!("    {}", fit(name_label, title)).fg(MUTED)];
    let show_size = both || !by_disk;
    let show_disk = both || by_disk;
    let right = |label: &str, active: bool| {
        let heading = if active {
            format!("{label} ↓")
        } else {
            label.to_string()
        };
        format!("{heading:>11}  ").fg(if active { ACCENT } else { MUTED })
    };
    if show_size {
        headings.push(right("Size", app.sort == Sort::Size));
    }
    if show_disk {
        headings.push(right("On disk", by_disk));
    }
    headings.push(
        fit(
            if share <= 7 {
                "Share"
            } else if by_disk {
                "Disk share"
            } else {
                "Size share"
            },
            share,
        )
        .fg(MUTED),
    );
    if modified > 0 {
        headings.push(if app.sort == Sort::Modified {
            "Modified ↓".fg(ACCENT)
        } else {
            "Modified".fg(MUTED)
        });
    }
    paint(f, row(area, 0), Line::from(headings), PANEL);
    let total = app
        .scan
        .as_ref()
        .and_then(|s| s.current())
        .and_then(|d| if by_disk { d.allocated } else { Some(d.size) });
    if app.rows.is_empty() {
        let text = if !app.filter.is_empty() {
            "No matches   ·   Esc Clear filter"
        } else if !listing.entries.is_empty() {
            "Only hidden items   ·   . Show hidden"
        } else if listing.issues.count > 0 {
            "Items could not be read   ·   ! Details"
        } else {
            "Empty folder   ·   n New folder"
        };
        return empty(f, area, text);
    }
    let window = app.cursor.window(app.rows.len(), area.height as usize - 1);
    for (y, i) in window.enumerate() {
        let index = app.rows[i];
        let entry = &listing.entries[index];
        let (suffix, color) = match entry.kind {
            Kind::Folder => (MAIN_SEPARATOR_STR, FOLDER),
            Kind::Link => ("@", GOLD),
            Kind::File => ("", TEXT),
            Kind::Other => ("", MUTED),
        };
        let usage = app.usage(entry);
        let partial = usage.as_ref().is_some_and(|u| u.partial);
        let pending = entry.kind == Kind::Folder && usage.is_none();
        let size = if let Some(u) = &usage {
            format!("{}{}", if partial { "≥" } else { "" }, format_size(u.size))
        } else if pending {
            let seen = listing
                .measuring
                .get(&entry.path)
                .map_or(0, |v| v.load(Relaxed));
            if seen > 0 {
                format!("≥{}", format_size(seen))
            } else if app.scan_job.is_some() {
                "…".into()
            } else {
                "?".into()
            }
        } else {
            "—".into()
        };
        let allocated = usage.as_ref().and_then(|u| u.allocated);
        let disk = if pending && app.scan_job.is_some() {
            "…".into()
        } else if partial && allocated.is_some() {
            format!("≥{}", allocation(allocated))
        } else {
            allocation(allocated)
        };
        let mut cells = vec![
            fit(&(name(&entry.path) + suffix), title - 1).fg(color),
            " ".into(),
        ];
        let value = |text: String, active: bool| {
            format!("{text:>11}  ").fg(if pending || partial {
                GOLD
            } else if active {
                ACCENT
            } else {
                TEXT
            })
        };
        if show_size {
            cells.push(value(size, app.sort == Sort::Size));
        }
        if show_disk {
            cells.push(value(disk, by_disk));
        }
        if share > 0 {
            let bytes = if by_disk {
                allocated
            } else {
                usage.map(|u| u.size)
            };
            share_cells(&mut cells, bytes, total, share);
        }
        if modified > 0 {
            cells.push(fit(&date(entry), modified).fg(MUTED));
        }
        render_item(
            f,
            row(area, y + 1),
            i == app.cursor.selected,
            app.marked.contains_key(&entry.path),
            cells,
        );
    }
}

fn details(f: &mut Frame, app: &App, area: Rect) {
    let width = area.width as usize - 2;
    if let Some(Dialog::Input(prompt, input)) = &app.dialog {
        let label = match prompt {
            Prompt::Filter(_) => "Filter",
            Prompt::NewFolder => "New folder",
            Prompt::Rename(_) => "Rename",
            Prompt::GoTo => "Go to",
        };
        let value = shorten(input, width.saturating_sub(label.width() + 4));
        let x = 3 + label.width() + value.width();
        paint(
            f,
            area,
            Line::from(vec![format!("  {label} ").bold().fg(ACCENT), value.into()]),
            PICK,
        );
        f.set_cursor_position((x as u16, area.y));
    } else if let Some(msg) = &app.notice {
        let value = shorten(&msg.message, width.saturating_sub(3));
        let line = if msg.error {
            format!("  ! {value}").fg(ERROR)
        } else {
            format!("  {value}").fg(ACCENT)
        };
        paint(f, area, line, BASE);
    } else if let Some(entry) = app.selected() {
        let path = if app.tab == Tab::Files {
            let detail = match app.usage(entry) {
                // Keep the other measurement visible when only one column fits.
                Some(u) if (area.width as usize) < BOTH_SIZES_WIDTH => {
                    let prefix = if u.partial { "≥" } else { "" };
                    if app.sort == Sort::Allocated {
                        format!("{prefix}{} logical", format_size(u.size))
                    } else {
                        format!("{prefix}{} on disk", allocation(u.allocated))
                    }
                }
                Some(u) if entry.kind == Kind::Folder => format!(
                    "{} file{}  ·  {} on disk{}",
                    u.count,
                    if u.count == 1 { "" } else { "s" },
                    allocation(u.allocated),
                    if u.partial { "  ·  incomplete" } else { "" }
                ),
                Some(u) => format!("{} on disk  ·  {}", allocation(u.allocated), date(entry)),
                None if entry.kind == Kind::Folder && app.scan_job.is_some() => {
                    "Measuring contents…".into()
                }
                None if entry.kind == Kind::Folder => "Size unknown  ·  r Retry".into(),
                None => date(entry),
            };
            let available = width.saturating_sub(detail.width() + 5);
            if available < 4 {
                detail
            } else {
                format!("{}  ·  {detail}", shorten(&name(&entry.path), available))
            }
        } else {
            entry.path.display().to_string()
        };
        paint(
            f,
            area,
            format!("  {}", shorten(&path, width)).fg(MUTED),
            BASE,
        );
    }
}

fn reclaim_estimate(app: &App) -> Result<String, &'static str> {
    match &app.selection {
        Some(s) if s.incomplete && s.folders > 0 && app.scan_job.is_some() => Err("Measuring…"),
        Some(s) if s.incomplete && s.bytes == 0 => Err("Estimate incomplete"),
        Some(s) if s.incomplete => Ok(format!("≈{} (partial)", format_size(s.bytes))),
        Some(s) => Ok(format!("≈{}", format_size(s.bytes))),
        None if app.selection_job.is_some() => Err("Measuring…"),
        None => Err("Estimate unavailable"),
    }
}

fn status(f: &mut Frame, app: &App, area: Rect) {
    if matches!(app.dialog, Some(Dialog::Input(..)))
        && let Some(msg) = &app.notice
    {
        return paint(
            f,
            area,
            format!("  {}", shorten(&msg.message, area.width as usize - 3)).fg(ERROR),
            BASE,
        );
    }
    let width = area.width as usize;
    if app.tab != Tab::Duplicates
        && !app.marked.is_empty()
        && app.action.is_none()
        && app.listing_job.is_none()
    {
        let count = app.marked.len();
        let label = match reclaim_estimate(app) {
            Ok(amount) => [
                format!("{count} marked  ·  {amount} freed after emptying Trash"),
                format!("{count} marked · {amount} to free"),
                format!("{count} · {amount}"),
            ]
            .into_iter()
            .find(|line| line.width() + 2 <= width)
            .unwrap_or(amount),
            Err(message) => format!("{count} marked · {message}"),
        };
        let right = if let Some(job) = &app.scan_job {
            format!("Scanning {} files ", job.progress.items.load(Relaxed))
        } else if app.selection.as_ref().is_some_and(|s| s.shared) {
            "Shared data excluded ".into()
        } else {
            String::new()
        };
        let right = if label.width() + right.width() + 3 <= width {
            right
        } else {
            String::new()
        };
        return paint(
            f,
            area,
            Line::from(vec![
                "  ".into(),
                fit(&label, width - 2 - right.width()).fg(ACCENT).bold(),
                right.fg(MUTED),
            ]),
            PANEL,
        );
    }
    let progress = if let Some(job) = &app.action {
        let p = &job.progress;
        let count = p.total.load(Relaxed);
        let mut label = if p.cancelled() {
            "Stopping…".to_string()
        } else if p.verifying.load(Relaxed) {
            "Verifying".to_string()
        } else {
            app.action_label.to_string()
        };
        if count > 0 {
            label += &format!("  {}/{count}", p.items.load(Relaxed));
        }
        let bytes = if p.verifying.load(Relaxed) {
            &p.verified
        } else {
            &p.bytes
        };
        if bytes.load(Relaxed) > 0 {
            label += &format!("  ·  {}", format_size(bytes.load(Relaxed)));
        }
        Some(label)
    } else if let Some(job) = &app.listing_job {
        Some(format!(
            "{}  ·  {} items",
            if job.progress.sorting.load(Relaxed) {
                "Sorting"
            } else {
                "Reading folder"
            },
            job.progress.items.load(Relaxed)
        ))
    } else if let Some(job) = &app.scan_job {
        Some(format!(
            "Scanning  ·  {} files  ·  {}",
            job.progress.items.load(Relaxed),
            format_size(job.progress.bytes.load(Relaxed))
        ))
    } else if let Some(job) = &app.dup_job {
        let total = job.progress.total.load(Relaxed);
        Some(if total == 0 {
            "Grouping files by size…".to_string()
        } else {
            format!(
                "Checking {}/{total}  ·  {} read",
                job.progress.items.load(Relaxed),
                format_size(job.progress.bytes.load(Relaxed))
            )
        })
    } else {
        None
    };
    let (label, right) = if let Some(msg) = progress {
        (msg, "Esc Cancel ".into())
    } else if app.filter_job.is_some() {
        ("Finding matches…".to_string(), String::new())
    } else if app.tree_job.is_some() {
        ("Updating tree…".to_string(), String::new())
    } else if app.clipboard_job.is_some() {
        ("Preparing selection…".to_string(), "Esc Cancel ".into())
    } else {
        let (position, count) = match app.tab {
            Tab::Files => (app.cursor.selected, app.rows.len()),
            Tab::Tree => (app.tree.cursor.selected, app.tree.rows.len()),
            Tab::TopFiles => (
                app.top.selected,
                app.scan.as_ref().map_or(0, |s| s.top.len()),
            ),
            Tab::Duplicates => (
                app.group,
                app.duplicates.as_ref().map_or(0, |d| d.groups.len()),
            ),
        };
        let right = if count == 0 {
            String::new()
        } else {
            format!(" {} / {count} ", position + 1)
        };
        let label = if let Some(clip) = &app.clipboard {
            let verb = if clip.mode == Transfer::Copy {
                "Copy"
            } else {
                "Move"
            };
            let what = if clip.remaining().len() == 1 {
                name(&clip.remaining()[0].path)
            } else {
                format!("{} items", clip.remaining().len())
            };
            format!("{verb}  ·  {what}   p Paste")
        } else if app.issue_count() > 0 {
            format!("{} skipped   ! Details", app.issue_count())
        } else if app.listing.is_none() {
            "r Retry   L Go to path".into()
        } else if app.tab != Tab::Files && app.selected().is_none() {
            "1 Files   r Refresh".into()
        } else if app.tab == Tab::Files {
            if let Some(reason) = &app.stopped {
                format!("{reason}   r Retry")
            } else if width >= 70 {
                "Space Mark   Shift+↑↓ Extend   d Trash   i Details".into()
            } else {
                "Space Mark   d Trash".into()
            }
        } else if app.tab == Tab::Duplicates {
            "K Keep   d Trash   i Details".into()
        } else {
            if width < 50 {
                "Space Mark   d Trash".into()
            } else {
                "Space Mark   Shift+↑↓ Extend   d Trash".into()
            }
        };
        (label, right)
    };
    paint(
        f,
        area,
        Line::from(vec![
            "  ".into(),
            fit(&label, width.saturating_sub(right.width() + 2)).fg(if app.busy() {
                GOLD
            } else {
                MUTED
            }),
            right.fg(MUTED),
        ]),
        BASE,
    );
}

fn shortcuts(f: &mut Frame, app: &App, area: Rect) {
    let keys: &[(&str, &str)] = match (&app.dialog, app.tab) {
        (Some(Dialog::Input(_, _)), _) => {
            &[("Enter", "Apply"), ("Esc", "Cancel"), ("Ctrl+U", "Clear")]
        }
        (Some(Dialog::AcrossVolumes(_)), _) => &[("Esc", "Cancel"), ("m", "Move")],
        (Some(Dialog::Trash { .. }), _) => &[("Esc", "Cancel"), ("y", "Trash")],
        (Some(Dialog::TrashMarked), _) if app.selection.is_none() => &[("Esc", "Cancel")],
        (Some(Dialog::TrashMarked), _) => &[("Esc", "Cancel"), ("y", "Trash all"), ("↑↓", "List")],
        (Some(_), _) => &[("Esc", "Close"), ("↑↓", "Scroll")],
        _ if app.listing_job.is_some() && app.tab == Tab::Files => {
            &[("/", "Filter"), ("L", "Go to"), ("Esc", "Cancel")]
        }
        _ if app.listing.is_none() => &[("r", "Retry"), ("L", "Go to")],
        (_, Tab::Files | Tab::Tree | Tab::TopFiles) if !app.marked.is_empty() => &[
            (
                "d",
                if area.width < 42 {
                    "Trash"
                } else {
                    "Trash marked"
                },
            ),
            ("Space", "Toggle"),
            ("Esc", "Clear"),
            ("Shift+↑↓", "Extend"),
            ("y", "Copy"),
            ("x", "Cut"),
        ],
        _ if app.tab != Tab::Files && app.selected().is_none() => {
            &[("1", "Files"), ("r", "Refresh"), ("Tab", "View")]
        }
        (_, Tab::Files) => &[
            ("Enter", "Open"),
            ("←", "Up"),
            ("s", "Sort"),
            ("/", "Filter"),
            ("r", "Refresh"),
            (".", if app.hidden { "Hide dots" } else { "Show dots" }),
            ("L", "Go to"),
        ],
        (_, Tab::Tree) => &[
            ("Enter", "Toggle"),
            ("→", "Open"),
            ("e", "Expand all"),
            ("c", "Collapse"),
            ("r", "Refresh"),
        ],
        (_, _) => &[
            ("Enter", "Reveal"),
            ("↑↓", "Move"),
            ("r", "Refresh"),
            ("Tab", "View"),
        ],
    };
    let mut line = Line::from("  ");
    let reserve = if app.dialog.is_some() { 0 } else { 15 };
    let width = area.width as usize;
    for &(key, text) in keys {
        if line.width() + key.width() + text.width() + 3 + reserve > width {
            continue;
        }
        line.push_span(key.fg(ACCENT).bold());
        line.push_span(format!(" {text}  "));
    }
    if reserve > 0 {
        line.push_span(" ".repeat(width - line.width() - reserve));
        line.push_span("?".fg(ACCENT).bold());
        line.push_span(" Help  ");
        line.push_span("q".fg(ACCENT).bold());
        line.push_span(" Quit  ");
    }
    paint(f, area, line, PANEL);
}
