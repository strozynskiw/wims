use super::*;

pub fn draw(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(scan) = &app.scan else { return };
    if app.top_job.is_some() {
        return empty(f, area, "Ranking files…");
    }
    if scan.top.is_empty() {
        return empty(f, area, "No regular files found");
    }
    let width = area.width as usize;
    let parent = if width >= 62 { width / 3 } else { 0 };
    let size = if width >= 75 { 13 } else { 0 };
    let title = width - 4 - 13 - size - parent;
    let heading = format!(
        "    {}{}{}{:>11}  ",
        fit("Name", title),
        fit("Folder", parent),
        fit("       Size", size),
        "On disk ↓"
    );
    paint(f, row(area, 0), heading.fg(MUTED), PANEL);
    let window = app.top.window(scan.top.len(), area.height as usize - 1);
    for (y, i) in window.enumerate() {
        let entry = &scan.files[scan.top[i]];
        let dir = entry
            .path
            .parent()
            .and_then(|path| path.strip_prefix(&app.path).ok())
            .filter(|path| !path.as_os_str().is_empty())
            .map_or_else(|| ".".into(), |path| path.display().to_string());
        let cells = vec![
            (fit(&name(&entry.path), title - 1) + " ").fg(TEXT),
            fit(&dir, parent).fg(MUTED),
            size_cell(entry.size, size > 0),
            format!("{:>11}  ", allocation(entry.allocated)).fg(ACCENT),
        ];
        render_item(
            f,
            row(area, y + 1),
            i == app.top.selected,
            app.marked.contains_key(&entry.path),
            cells,
        );
    }
}
