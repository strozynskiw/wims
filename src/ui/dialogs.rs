use ratatui::widgets::{Block, Borders, Clear};

use super::*;

const HELP: &[(&str, &str)] = &[
    ("1 2 3 4", "Files, Tree, Top Files, Duplicates"),
    ("Tab / Shift+Tab", "Next or previous view"),
    ("j k / ↓ ↑", "Move selection"),
    ("g G / PgUp PgDn", "First, last or page"),
    ("Enter", "Open, expand or reveal in Files"),
    ("l / →", "Open folder from Tree or Files"),
    ("h / ← / ⌫", "Parent folder, reuse scan"),
    ("[ ]", "Back and forward"),
    ("L", "Go to a path"),
    ("/", "Filter names in Files"),
    ("s", "On disk / size / name / date"),
    ("S", "Largest on disk first"),
    (".", "Show or hide dotfiles"),
    ("Space", "Mark in Files, Tree or Top Files"),
    ("Shift + ↑↓", "Extend the selection"),
    ("y x p", "Copy, cut, paste without replacing"),
    ("n / R", "New folder or rename"),
    ("Ctrl+U", "Clear text in a prompt"),
    ("d / Delete", "Trash marked items or current item"),
    ("e / c", "Expand or collapse the tree"),
    ("K", "Keep this duplicate"),
    ("i / !", "Item details or skipped paths"),
    ("r", "Rescan this folder or retry"),
    ("Esc", "Cancel work or clear selection"),
    ("q", "Quit"),
];

fn marked_lines(app: &mut App, width: usize, height: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    match reclaim_estimate(app) {
        Err(message) => lines.push(Line::from(message).fg(GOLD)),
        Ok(estimate) => {
            let summary = format!("{estimate} freed after emptying Trash");
            if summary.width() > width {
                lines.push(Line::from(estimate).fg(ACCENT).bold());
                lines.push(Line::from("After emptying Trash").fg(ACCENT));
            } else {
                lines.push(Line::from(summary).fg(ACCENT).bold());
            }
        }
    }
    let Some(selection) = &app.selection else {
        return lines;
    };
    let logical = format!("  ·  {} logical", format_size(selection.logical));
    if !selection.incomplete && lines.len() == 1 && lines[0].width() + logical.width() <= width {
        lines[0].push_span(logical.fg(MUTED));
    }
    if selection.folders > 0 {
        lines.push(Line::from("Includes folder contents").fg(GOLD));
    }
    if !app.filter.is_empty() {
        lines.push(Line::from("Filter won't limit Trash").fg(GOLD));
    }
    if selection.shared && lines.len() + 1 < height {
        lines.push(Line::from("Shared data excluded").fg(MUTED));
    }
    if lines.len() + 1 < height {
        lines.push(Line::from(shorten(&app.path.to_string_lossy(), width)).fg(MUTED));
    }
    let slots = height.saturating_sub(lines.len());
    let count = selection.entries.len();
    app.dialog_scroll = app.dialog_scroll.min(count.saturating_sub(slots));
    // Keep the summary in view and only format the visible slice.
    for (offset, entry) in selection
        .entries
        .iter()
        .enumerate()
        .skip(app.dialog_scroll)
        .take(slots)
    {
        let suffix = match entry.kind {
            Kind::Folder => MAIN_SEPARATOR_STR,
            Kind::Link => "@",
            _ => "",
        };
        let number = format!("{}  ", offset + 1);
        let label = shorten(
            &entry
                .path
                .strip_prefix(&app.path)
                .ok()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(&entry.path)
                .to_string_lossy(),
            width.saturating_sub(number.len() + suffix.len()),
        );
        lines.push(Line::from(vec![
            number.fg(MUTED),
            format!("{label}{suffix}").fg(TEXT),
        ]));
    }
    lines
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let Some(dialog) = &app.dialog else { return };
    let area = f.area();
    let w = area.width.saturating_sub(2).min(78);
    let width = w as usize - 4;
    let mut lines = Vec::new();
    let mut footer = " ↑↓ Scroll    Esc Close ";
    let marked_title;
    let (title, color) = match dialog {
        Dialog::Input(..) => return,
        Dialog::Help => {
            for &(key, text) in HELP {
                let key_width = if width >= 51 { 19 } else { 14 };
                lines.push(Line::from(vec![
                    fit(key, key_width).fg(ACCENT).bold(),
                    shorten(text, width - key_width).fg(TEXT),
                ]));
            }
            (" Keyboard shortcuts ", ACCENT)
        }
        Dialog::Issues => {
            for issues in app.issues() {
                for msg in &issues.examples {
                    lines.push(Line::from(shorten(msg, width)).fg(TEXT));
                }
            }
            if lines.is_empty() {
                lines.push(Line::from("No skipped paths"));
            }
            (" Skipped paths ", GOLD)
        }
        Dialog::Info(entry) => {
            lines.push(
                Line::from(shorten(&name(&entry.path), width))
                    .fg(ACCENT)
                    .bold(),
            );
            let kind = if entry.kind == Kind::File {
                format_size(entry.size)
            } else {
                format!("{:?}", entry.kind)
            };
            lines.push(Line::from(format!("{kind}   {}", date(entry))).fg(MUTED));
            if entry.kind == Kind::File {
                lines.push(
                    Line::from(format!("On disk   {}", allocation(entry.allocated))).fg(MUTED),
                );
            } else if let Some(usage) = app.usage(entry) {
                lines.push(Line::from(format!(
                    "Size      {}{}",
                    if usage.partial { "≥" } else { "" },
                    format_size(usage.size)
                )));
                lines.push(
                    Line::from(format!("On disk   {}", allocation(usage.allocated))).fg(MUTED),
                );
                lines.push(Line::from(format!(
                    "{} file{}{}",
                    usage.count,
                    if usage.count == 1 { "" } else { "s" },
                    if usage.partial { " (incomplete)" } else { "" }
                )));
            } else if app.tab == Tab::Tree
                && let Some(scan) = &app.scan
                && let Some(&index) = app.tree.rows.get(app.tree.cursor.selected)
                && let Some(dir) = scan.dirs.get(index)
                && dir.entry.path == entry.path
            {
                lines.push(Line::from(format!("Size      {}", format_size(dir.size))));
                lines
                    .push(Line::from(format!("On disk   {}", allocation(dir.allocated))).fg(MUTED));
            }
            lines.push(Line::from(""));
            let path = clean(&entry.path.to_string_lossy());
            let mut line = String::new();
            for ch in path.graphemes(true) {
                if line.width() + ch.width() > width {
                    lines.push(Line::from(std::mem::take(&mut line)));
                }
                line.push_str(ch);
            }
            lines.push(Line::from(line));
            (" Item details ", ACCENT)
        }
        Dialog::AcrossVolumes(dir) => {
            if let Some(clip) = &app.clipboard {
                let items = clip.remaining();
                let label = if items.len() == 1 {
                    name(&items[0].path)
                } else {
                    format!("{} remaining items", items.len())
                };
                lines.push(Line::from(shorten(&label, width)).bold());
            }
            lines.push(Line::from(shorten(&format!("To  {}", dir.display()), width)).fg(MUTED));
            lines.push(Line::from("Copy and verify bytes.").fg(ACCENT));
            lines.push(Line::from("Then trash each original.").fg(GOLD));
            footer = " Esc Cancel    m Move ";
            (" Move across volumes? ", GOLD)
        }
        Dialog::TrashMarked => {
            marked_title = format!(" Trash {} marked? ", app.marked.len());
            lines = marked_lines(app, width, area.height as usize - 2);
            footer = if app.selection.is_none() {
                " Esc Cancel "
            } else if width >= 36 {
                " ↑↓ List   Esc Cancel   y Trash all "
            } else {
                " ↑↓ List  Esc Back  y Trash "
            };
            (marked_title.as_str(), GOLD)
        }
        Dialog::Trash { entry, keep } => {
            let folder = entry.kind == Kind::Folder;
            let detail = match entry.kind {
                Kind::Folder => app.usage(entry).map_or_else(
                    || "Folder and all contents".into(),
                    |u| {
                        format!(
                            "{}{}  ·  {} file{} and all subfolders",
                            if u.partial { "≥" } else { "" },
                            format_size(u.size),
                            u.count,
                            if u.count == 1 { "" } else { "s" }
                        )
                    },
                ),
                Kind::File => format_size(entry.size),
                Kind::Link => "Link only".to_string(),
                Kind::Other => "Special file".to_string(),
            };
            lines.push(Line::from(shorten(&name(&entry.path), width)).bold());
            if let Some(parent) = entry.path.parent() {
                lines.push(Line::from(shorten(&parent.to_string_lossy(), width)).fg(MUTED));
            }
            lines.push(Line::from(detail).fg(if folder { GOLD } else { TEXT }));
            if let Some(retained) = keep {
                lines.push(
                    Line::from(format!(
                        "Keep  {}",
                        shorten(&retained.path.to_string_lossy(), width - 6)
                    ))
                    .fg(ACCENT),
                );
            }
            footer = " Esc Cancel    y Trash ";
            (" Move to Trash? ", GOLD)
        }
    };
    let max_height = if matches!(
        app.dialog,
        Some(Dialog::AcrossVolumes(_) | Dialog::Trash { .. } | Dialog::TrashMarked)
    ) {
        area.height
    } else {
        area.height.saturating_sub(2)
    };
    let h = (lines.len() as u16 + 2).min(max_height);
    let rect = Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h);
    let inner = Rect::new(rect.x + 2, rect.y + 1, w - 4, h - 2);
    let scroll = if matches!(app.dialog, Some(Dialog::TrashMarked)) {
        0
    } else {
        app.dialog_scroll = app
            .dialog_scroll
            .min(lines.len().saturating_sub(inner.height as usize));
        app.dialog_scroll as u16
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(title.bold())
        .title_bottom(footer)
        .style(Style::new().bg(PANEL).fg(TEXT))
        .border_style(Style::new().fg(color));
    f.render_widget(Clear, rect);
    f.render_widget(block, rect);
    f.render_widget(Paragraph::new(lines).fg(TEXT).scroll((scroll, 0)), inner);
}
