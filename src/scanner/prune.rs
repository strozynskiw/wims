//! Remove completed Trash targets from the existing snapshot. Never enumerate
//! the filesystem here. An unrelated change belongs to the next manual refresh.
use super::*;

#[derive(Default)]
pub struct Removals {
    paths: HashSet<PathBuf>,
    parents: HashMap<PathBuf, Option<Entry>>,
}

impl Removals {
    pub fn collect(entries: &[Entry], completed: usize, progress: &Progress) -> io::Result<Self> {
        let mut removed = Self::default();
        let mut parents = HashSet::new();
        for (i, entry) in entries.iter().enumerate() {
            progress.check()?;
            // A failed preflight can also mean the item was removed externally.
            if i < completed
                || fs::symlink_metadata(&entry.path)
                    .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                removed.paths.insert(entry.path.clone());
                if let Some(parent) = entry.path.parent() {
                    parents.insert(parent);
                }
            }
        }
        // Moving a child changes its parent's mtime. Update just that metadata
        // so a subsequent operation on the same folder can pass check_current.
        for path in parents {
            progress.check()?;
            removed
                .parents
                .insert(path.to_owned(), Entry::read(path.to_owned()).ok());
        }
        Ok(removed)
    }

    fn updated(&self, entry: &Entry) -> Entry {
        self.parents
            .get(&entry.path)
            .and_then(Option::as_ref)
            .filter(|now| now.kind == entry.kind && now.identity == entry.identity)
            .unwrap_or(entry)
            .clone()
    }

    pub fn listing(
        &self,
        old: &Listing,
        p: &Progress,
    ) -> io::Result<(Listing, Vec<Option<usize>>)> {
        let mut entries = Vec::new();
        let mut names = Vec::new();
        let mut measuring = HashMap::new();
        let mut map = Vec::with_capacity(old.entries.len());
        for (entry, name) in old.entries.iter().zip(&old.names) {
            p.check()?;
            if self.paths.contains(&entry.path) {
                map.push(None);
                continue;
            }
            if let Some(counter) = old.measuring.get(&entry.path) {
                measuring.insert(entry.path.clone(), AtomicU64::new(counter.load(Relaxed)));
            }
            map.push(Some(entries.len()));
            entries.push(self.updated(entry));
            names.push(name.clone());
        }
        Ok((
            Listing {
                root: self.updated(&old.root),
                free: old.free,
                path: old.path.clone(),
                measuring,
                entries,
                names,
                issues: old.issues.clone(),
                single_file: old.single_file,
            },
            map,
        ))
    }

    pub fn scan(&self, old: &Scan, p: &Progress) -> io::Result<PrunedScan> {
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        let mut links = LinkCounts::new();
        let mut folders = vec![None; old.dirs.len()];
        let mut indices = vec![None; old.files.len()];
        let mut skip = vec![false; old.dirs.len()];
        // Parents precede children. Propagate a removed subtree without
        // resolving every nested path, and retain the surviving sibling order.
        for (i, old_dir) in old.dirs.iter().enumerate() {
            p.check()?;
            if skip[i] || self.paths.contains(&old_dir.entry.path) {
                for &child in &old_dir.children {
                    skip[child] = true;
                }
                continue;
            }
            let index = dirs.len();
            folders[i] = Some(index);
            let mut dir = Directory::new(self.updated(&old_dir.entry), old_dir.depth, 0);
            dir.partial = old_dir.partial;
            dir.other = old_dir
                .other
                .iter()
                .filter(|e| !self.paths.contains(&e.path))
                .cloned()
                .collect();
            dir.files.start = files.len();
            let affected = self.parents.contains_key(&old_dir.entry.path);
            for j in old_dir.files.clone() {
                p.check()?;
                let file = &old.files[j];
                if affected && self.paths.contains(&file.path) {
                    continue;
                }
                indices[j] = Some(files.len());
                add_file(&mut dir, file, &mut links, index);
                files.push(Arc::clone(file));
            }
            dir.files.end = files.len();
            dirs.push(dir);
        }
        if old.dirs.is_empty()
            && let Some(file) = old.files.first()
            && !self.paths.contains(&file.path)
        {
            indices[0] = Some(0);
            files.push(Arc::clone(file));
        }
        for (dir, mapped) in old.dirs.iter().zip(&folders) {
            if let Some(i) = mapped {
                dirs[*i].children = dir.children.iter().filter_map(|&j| folders[j]).collect();
            }
        }
        let root = folders.get(old.root).copied().flatten().unwrap_or(0);
        let scan = finish(dirs, files, links, old.issues.clone(), Some(root), p)?;
        Ok(PrunedScan {
            scan,
            folders,
            indices,
        })
    }
}

pub struct PrunedScan {
    pub scan: Scan,
    pub folders: Vec<Option<usize>>,
    pub indices: Vec<Option<usize>>,
}

impl PrunedScan {
    pub fn duplicates(&self, old: &Duplicates) -> (Duplicates, Vec<usize>) {
        let mut removed_groups = Vec::new();
        let mut result = Duplicates {
            issues: old.issues.clone(),
            ..Default::default()
        };
        for (i, group) in old.groups.iter().enumerate() {
            let kept: Vec<_> = group.iter().filter_map(|&j| self.indices[j]).collect();
            if kept.len() > 1 {
                result.savings += self.scan.files[kept[0]].size * (kept.len() - 1) as u64;
                result.groups.push(kept);
            } else {
                removed_groups.push(i);
            }
        }
        (result, removed_groups)
    }
}
