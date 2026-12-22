use super::*;

pub fn draw(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(scan) = &app.scan else { return };
    let Some(root) = scan.current() else {
        return empty(f, area, "Single file   ·   3 Top Files");
    };
    let width = area.width as usize;
    let bar = if width >= 70 { 17 } else { 0 };
    let count = if width >= 48 { 10 } else { 0 };
    let size = if width >= 75 { 13 } else { 0 };
    let title = width - 4 - 13 - size - count - bar;
    let heading = format!(
        "    {}{}{}{}{:>11}  ",
        fit("Folder", title),
        fit("Files", count),
        fit("Disk share", bar),
        fit("       Size", size),
        "On disk ↓"
    );
    paint(f, row(area, 0), heading.fg(MUTED), PANEL);
    let window = app
        .tree
        .cursor
        .window(app.tree.rows.len(), area.height as usize - 1);
    for (y, i) in window.enumerate() {
        let index = app.tree.rows[i];
        let dir = &scan.dirs[index];
        let indent = " ".repeat((2 * (dir.depth - root.depth)).min(title / 2));
        let arrow = if dir.children.is_empty() {
            "  "
        } else if app.tree.expanded[index] {
            "▾ "
        } else {
            "▸ "
        };
        let prefix = indent + arrow;
        let label = fit(
            &name(&dir.entry.path),
            title.saturating_sub(prefix.width() + 1),
        );
        let mut cells = vec![
            (prefix + &label + " ").fg(FOLDER),
            fit(&dir.count.to_string(), count).fg(MUTED),
        ];
        if bar > 0 {
            share_cells(&mut cells, dir.allocated, root.allocated, bar);
        }
        cells.push(size_cell(dir.size, size > 0));
        let prefix = if dir.partial && dir.allocated.is_some() {
            "≥"
        } else {
            ""
        };
        let disk = format!("{prefix}{}", allocation(dir.allocated));
        cells.push(format!("{disk:>11}  ").fg(ACCENT));
        render_item(
            f,
            row(area, y + 1),
            i == app.tree.cursor.selected,
            app.marked.contains_key(&dir.entry.path),
            cells,
        );
    }
}
