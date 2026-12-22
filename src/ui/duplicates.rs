use super::*;

pub fn draw(f: &mut Frame, app: &mut App, area: Rect) {
    let (Some(scan), Some(dups)) = (&app.scan, &app.duplicates) else {
        return;
    };
    let Some(group) = dups.groups.get(app.group) else {
        let msg = if app.issue_count() > 0 {
            "No matches in readable files   ·   ! Skipped paths"
        } else {
            "No duplicate files found"
        };
        return empty(f, area, msg);
    };
    let width = area.width as usize;
    let height = area.height as usize;
    let mut cursor = crate::app::Cursor {
        selected: app.group + 1 + app.copy,
        offset: app.dup_offset,
    };
    let window = cursor.window(dups.groups.len() + group.len(), height);
    app.dup_offset = cursor.offset;
    for (y, i) in window.enumerate() {
        if i > app.group && i <= app.group + group.len() {
            let copy = i - app.group - 1;
            let file = &scan.files[group[copy]];
            let path = file.path.strip_prefix(&app.path).unwrap_or(&file.path);
            let tag = if copy == 0 {
                "Keep   ".fg(ACCENT)
            } else {
                "Copy   ".fg(MUTED)
            };
            let cells = vec![tag, shorten(&path.to_string_lossy(), width - 12).fg(TEXT)];
            render_item(f, row(area, y), copy == app.copy, false, cells);
        } else {
            let index = if i <= app.group { i } else { i - group.len() };
            let other = &dups.groups[index];
            let entry = &scan.files[other[0]];
            let summary = format!("{} × {}  ", other.len(), format_size(entry.size));
            let label = fit(
                &name(&entry.path),
                width.saturating_sub(summary.width() + 4),
            );
            let line = Line::from(vec![
                if index == app.group {
                    "  ▾ ".fg(ACCENT)
                } else {
                    "  ▸ ".fg(MUTED)
                },
                label.bold(),
                summary.fg(GOLD),
            ]);
            paint(f, row(area, y), line, PANEL);
        }
    }
}
