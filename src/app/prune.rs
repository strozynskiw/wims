use super::*;
use crate::scanner::Removals;

// Keep the previous frame usable until all indices can switch together.
// Positions are in the old view so cursor movement during the job is respected.
#[derive(Default)]
struct Rows {
    kept: Vec<usize>,
    removed: Vec<usize>,
}

impl Rows {
    fn remap(old: &[usize], map: &[Option<usize>]) -> Self {
        let mut rows = Self::default();
        for (pos, &i) in old.iter().enumerate() {
            if let Some(new) = map[i] {
                rows.kept.push(new);
            } else {
                rows.removed.push(pos);
            }
        }
        rows
    }

    fn adjust(&self, cursor: &mut Cursor) {
        cursor.selected -= self.removed.partition_point(|&i| i < cursor.selected);
        cursor.offset -= self.removed.partition_point(|&i| i < cursor.offset);
        cursor.adjust(self.kept.len(), 0);
    }
}

pub(super) struct Pruned {
    listing: Listing,
    previous_rows: Arc<Vec<usize>>,
    rows: Rows,
    order: Option<Arc<Vec<usize>>>,
    scan: Option<Scan>,
    tree: Rows,
    expanded: Vec<bool>,
    top: Rows,
    duplicates: Option<Duplicates>,
    removed_groups: Vec<usize>,
    removed: Removals,
}

impl App {
    #[cfg(test)]
    pub(crate) fn test_trash(&mut self, entries: Vec<Entry>, recovery: PathBuf, limit: usize) {
        let entries = Arc::new(entries);
        self.trash_targets = Some(Arc::clone(&entries));
        let root = self.start.clone().unwrap();
        self.action = Some(Job::start(move |p| {
            Action::TrashMarked(entries).run_with_trash(&root, p, |path| {
                let i = p.items.load(Relaxed) as usize;
                if i == limit {
                    return Err(io::Error::other("Trash unavailable"));
                }
                std::fs::rename(path, recovery.join(i.to_string()))
            })
        }));
    }

    pub(super) fn prune_after_trash(&mut self, targets: Arc<Vec<Entry>>, completed: usize) {
        self.views.clear();
        self.top_job = None;
        let Some(listing) = self.listing.clone() else {
            return;
        };
        let scan = self.scan.clone();
        let order = self.order.clone();
        let rows = Arc::clone(&self.rows);
        let tree = Arc::clone(&self.tree.rows);
        let expanded = Arc::clone(&self.tree.expanded);
        let duplicates = self.duplicates.clone();
        self.dup_job = None;
        self.prune_job = Some(Job::start(move |p| {
            let removed = Removals::collect(&targets, completed, p)?;
            let (listing, map) = removed.listing(&listing, p)?;
            let mut update = Pruned {
                listing,
                rows: Rows::remap(&rows, &map),
                previous_rows: rows,
                order: order.map(|indices| Arc::new(Rows::remap(&indices, &map).kept)),
                scan: None,
                tree: Rows::default(),
                expanded: Vec::new(),
                top: Rows::default(),
                duplicates: None,
                removed_groups: Vec::new(),
                removed,
            };
            if let Some(old) = scan {
                let result = update.removed.scan(&old, p)?;
                update.expanded = expanded
                    .iter()
                    .zip(&result.folders)
                    .filter_map(|(&value, index)| index.map(|_| value))
                    .collect();
                update.tree = Rows::remap(&tree, &result.folders);
                update.top = Rows::remap(&old.top, &result.indices);
                if let Some(dups) = duplicates {
                    let (kept, removed) = result.duplicates(&dups);
                    update.duplicates = Some(kept);
                    update.removed_groups = removed;
                }
                update.scan = Some(result.scan);
            }
            Ok(update)
        }));
    }

    pub(super) fn apply_removals(&mut self, update: Pruned) {
        let filtering =
            self.filter_job.take().is_some() || !Arc::ptr_eq(&self.rows, &update.previous_rows);
        self.pending_filter = None;
        self.tree_job = None;
        retire(self.listing.replace(Arc::new(update.listing)));
        update.rows.adjust(&mut self.cursor);
        self.rows = Arc::new(update.rows.kept);
        self.order = update.order;
        if self.scan_job.is_some() {
            self.removed_during_scan.push(update.removed);
        }
        if let Some(scan) = update.scan {
            update.tree.adjust(&mut self.tree.cursor);
            self.tree.rows = Arc::new(update.tree.kept);
            self.tree.expanded = Arc::new(update.expanded);
            update.top.adjust(&mut self.top);
            retire((self.scan.replace(scan), self.duplicates.take()));
            if self.tree.rows.is_empty() {
                self.build_tree();
            }
            if let Some(dups) = update.duplicates {
                self.group -= update.removed_groups.partition_point(|&i| i < self.group);
                self.group = self.group.min(dups.groups.len().saturating_sub(1));
                self.copy = dups
                    .groups
                    .get(self.group)
                    .map_or(0, |g| self.copy.min(g.len() - 1));
                self.duplicates = Some(Arc::new(dups));
            } else if self.tab == Tab::Duplicates {
                self.ensure_analysis();
            }
        }
        if filtering || self.order.is_none() {
            self.filter_rows(None);
        }
    }
}
