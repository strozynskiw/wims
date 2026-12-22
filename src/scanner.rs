use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::hash::Hasher;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::SystemTime;

use crate::job::Progress;
use crate::storage::{self, FileId};

mod prune;
pub use prune::Removals;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Folder,
    File,
    Link,
    Other,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub path: PathBuf,
    pub kind: Kind,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub local_modified: Option<chrono::NaiveDateTime>,
    identity: Option<FileId>,
    pub allocated: Option<u64>,
    links: u64,
}

impl Entry {
    pub fn read(path: PathBuf) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(&path)?;
        Ok(Self::new(path, &metadata))
    }

    fn new(path: PathBuf, metadata: &Metadata) -> Self {
        let storage = storage::inspect(&path, metadata);
        let kind = if metadata.is_dir() {
            Kind::Folder
        } else if metadata.is_file() {
            Kind::File
        } else if metadata.is_symlink() {
            Kind::Link
        } else {
            Kind::Other
        };
        let modified = metadata.modified().ok();
        Self {
            path,
            kind,
            size: if kind == Kind::File {
                metadata.len()
            } else {
                0
            },
            modified,
            // Resolve the local time zone on the worker, never during a draw.
            local_modified: modified
                .map(|time| chrono::DateTime::<chrono::Local>::from(time).naive_local()),
            identity: storage.id,
            allocated: if kind == Kind::File {
                storage.allocated
            } else {
                None
            },
            links: storage.links,
        }
    }

    pub fn check_current(&self) -> io::Result<()> {
        let now = Self::read(self.path.clone())?;
        let replaced = self.identity != now.identity;
        if replaced
            || self.kind != now.kind
            || self.size != now.size
            || self.modified != now.modified
        {
            return Err(io::Error::other("Item changed. Refresh and try again."));
        }
        Ok(())
    }
}

#[derive(Default, Clone)]
pub struct Issues {
    pub count: usize,
    pub examples: Vec<String>,
}

impl Issues {
    fn record(&mut self, path: &Path, error: io::Error) {
        self.count += 1;
        if self.examples.len() < 50 {
            self.examples.push(format!("{} — {error}", path.display()));
        }
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Allocated,
    Size,
    Name,
    Modified,
}

impl Sort {
    pub fn next(self) -> Self {
        match self {
            Self::Allocated => Self::Size,
            Self::Size => Self::Name,
            Self::Name => Self::Modified,
            Self::Modified => Self::Allocated,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Links {
    bytes: u64,
    seen: u64,
    total: u64,
}

#[derive(Clone, Debug)]
pub struct Usage {
    // Index in Scan::dirs for the folder owning this rollup.
    directory: usize,
    pub size: u64,
    pub allocated: Option<u64>,
    pub count: usize,
    pub partial: bool,
    // Only needed for folders that share file data with other entries.
    shared: Option<Arc<Vec<(FileId, Links)>>>,
}

pub type FolderSizes = HashMap<PathBuf, Usage>;

impl Entry {
    pub fn usage(&self, folders: Option<&FolderSizes>) -> Option<Usage> {
        match self.kind {
            Kind::File => Some(Usage {
                directory: 0,
                size: self.size,
                allocated: self.allocated,
                count: 1,
                partial: false,
                shared: None,
            }),
            Kind::Folder => folders?.get(&self.path).cloned(),
            Kind::Link | Kind::Other => None,
        }
    }
}

pub struct Listing {
    root: Entry,
    pub free: Option<u64>,
    pub measuring: HashMap<PathBuf, AtomicU64>,
    pub path: PathBuf,
    pub entries: Vec<Entry>,
    pub names: Vec<String>,
    pub issues: Issues,
    pub single_file: bool,
}

pub fn list(path: &Path, progress: &Progress) -> io::Result<Listing> {
    let path = path.canonicalize()?;
    let root = Entry::read(path.clone())?;
    let mut entries = Vec::new();
    let mut issues = Issues::default();
    let single_file = root.kind != Kind::Folder;
    if single_file {
        entries.push(root.clone());
    } else {
        for item in fs::read_dir(&path)? {
            progress.check()?;
            match item {
                Ok(item) => match Entry::read(item.path()) {
                    Ok(entry) => entries.push(entry),
                    Err(error) => issues.record(&item.path(), error),
                },
                Err(error) => issues.record(&path, error),
            }
            progress.items.fetch_add(1, Relaxed);
        }
    }
    let dir = if single_file {
        path.parent().unwrap_or(&path)
    } else {
        &path
    };
    let free = storage::available(dir);
    build_listing(root, entries, issues, free, progress)
}

fn build_listing(
    root: Entry,
    entries: Vec<Entry>,
    issues: Issues,
    free: Option<u64>,
    progress: &Progress,
) -> io::Result<Listing> {
    progress.check()?;
    progress.sorting.store(true, Relaxed);
    // Fold each filename once. Reuse it for all subsequent live searches.
    let mut measuring = HashMap::new();
    let mut names = Vec::with_capacity(entries.len());
    for entry in &entries {
        progress.check()?;
        if entry.kind == Kind::Folder {
            measuring.insert(entry.path.clone(), AtomicU64::default());
        }
        names.push(
            entry
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase(),
        );
    }
    Ok(Listing {
        path: root.path.clone(),
        single_file: root.kind != Kind::Folder,
        root,
        free,
        measuring,
        entries,
        names,
        issues,
    })
}

impl Selection {
    // Work from the current scan, without revisiting descendants or the disk.
    // A group of hard links releases its blocks only with the very last name.
    pub fn measure(
        marked: &BTreeMap<PathBuf, Entry>,
        folders: Option<&FolderSizes>,
        progress: &Progress,
    ) -> io::Result<Selection> {
        let mut result = Selection::default();
        let mut groups = HashMap::<FileId, Links>::new();
        let mut include = |id, group: Links| {
            groups
                .entry(id)
                .and_modify(|g| g.seen += group.seen)
                .or_insert(group);
        };
        for entry in marked.values() {
            progress.check()?;
            result.entries.push(entry.clone());
            result.folders += usize::from(entry.kind == Kind::Folder);
            if entry.kind == Kind::Link {
                continue;
            }
            let Some(usage) = entry.usage(folders) else {
                result.incomplete = true;
                continue;
            };
            result.logical = result.logical.saturating_add(usage.size);
            result.incomplete |= usage.partial;
            let Some(mut bytes) = usage.allocated else {
                result.incomplete = true;
                continue;
            };
            if entry.kind == Kind::File && entry.links != 1 {
                if entry.links > 1
                    && let Some(id) = entry.identity
                {
                    include(
                        id,
                        Links {
                            bytes,
                            seen: 1,
                            total: entry.links,
                        },
                    );
                } else {
                    result.incomplete = true;
                }
                continue;
            }
            if let Some(shared) = &usage.shared {
                for &(id, group) in shared.iter() {
                    progress.check()?;
                    bytes = bytes.saturating_sub(group.bytes);
                    include(id, group);
                }
            }
            result.bytes = result.bytes.saturating_add(bytes);
        }
        for group in groups.into_values() {
            progress.check()?;
            if group.seen == group.total {
                result.bytes = result.bytes.saturating_add(group.bytes);
            } else {
                result.shared = true;
            }
        }
        Ok(result)
    }
}

impl Listing {
    pub fn order(
        &self,
        sort: Sort,
        folders: Option<&FolderSizes>,
        progress: &Progress,
    ) -> io::Result<Vec<usize>> {
        let mut order: Vec<_> = (0..self.entries.len()).collect();
        let sizes = if matches!(sort, Sort::Size | Sort::Allocated) {
            self.entries
                .iter()
                .map(|entry| {
                    let usage = entry.usage(folders)?;
                    if sort == Sort::Size {
                        Some(usage.size)
                    } else {
                        usage.allocated
                    }
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        progress.check()?;
        order.sort_unstable_by(|&a, &b| {
            let left = &self.entries[a];
            let right = &self.entries[b];
            let by_folder = (left.kind != Kind::Folder).cmp(&(right.kind != Kind::Folder));
            match sort {
                Sort::Size | Sort::Allocated => sizes[b].cmp(&sizes[a]),
                Sort::Name => by_folder,
                Sort::Modified => by_folder.then_with(|| right.modified.cmp(&left.modified)),
            }
            .then_with(|| self.names[a].cmp(&self.names[b]))
            .then_with(|| left.path.cmp(&right.path))
        });
        progress.check()?;
        Ok(order)
    }
}

#[derive(Default)]
pub struct Selection {
    pub entries: Vec<Entry>,
    pub folders: usize,
    pub logical: u64,
    pub bytes: u64,
    pub incomplete: bool,
    pub shared: bool,
}

pub struct Directory {
    pub entry: Entry,
    pub children: Vec<usize>,
    pub size: u64,
    pub allocated: Option<u64>,
    pub count: usize,
    pub depth: usize,
    pub partial: bool,
    branch: usize,
    files: std::ops::Range<usize>,
    // Links and special entries belong in Files without contributing to totals.
    other: Vec<Entry>,
}

#[derive(Clone)]
pub struct Scan {
    pub root: usize,
    pub folders: Arc<FolderSizes>,
    pub dirs: Arc<Vec<Directory>>,
    pub files: Arc<Vec<Arc<Entry>>>,
    pub top: Vec<usize>,
    pub issues: Issues,
}

impl Directory {
    fn new(entry: Entry, depth: usize, branch: usize) -> Self {
        Self {
            entry,
            children: Vec::new(),
            size: 0,
            allocated: Some(0),
            count: 0,
            depth,
            branch,
            partial: false,
            files: 0..0,
            other: Vec::new(),
        }
    }
}

impl Scan {
    pub fn directory(&self, path: &Path) -> Option<usize> {
        self.folders.get(path).map(|u| u.directory)
    }

    pub fn current(&self) -> Option<&Directory> {
        self.dirs.get(self.root)
    }

    // Every directory owns a contiguous range of its immediate files. Opening
    // it costs only the width of that directory, regardless of subtree depth.
    pub fn listing(&self, path: &Path, free: Option<u64>, p: &Progress) -> io::Result<Listing> {
        let Some(dir) = self.directory(path).map(|i| &self.dirs[i]) else {
            return list(path, p);
        };
        if dir.partial {
            // Surface permission errors instead of showing an inaccessible folder as empty.
            return list(path, p);
        }
        let mut entries =
            Vec::with_capacity(dir.files.len() + dir.children.len() + dir.other.len());
        let children = dir.children.iter().map(|&i| &self.dirs[i].entry);
        let files = self.files[dir.files.clone()].iter().map(AsRef::as_ref);
        for entry in children.chain(files).chain(&dir.other) {
            p.check()?;
            entries.push(entry.clone());
        }
        let volume = |e: &Entry| e.identity.map(|(device, _)| device);
        let free = if self
            .current()
            .is_some_and(|d| volume(&d.entry) == volume(&dir.entry))
        {
            free
        } else {
            storage::available(path)
        };
        build_listing(dir.entry.clone(), entries, Issues::default(), free, p)
    }

    fn file_indices(&self, p: &Progress) -> io::Result<Vec<usize>> {
        if self.root == 0 {
            return Ok((0..self.files.len()).collect());
        }
        let mut indices = Vec::with_capacity(self.dirs[self.root].count);
        let mut pending = vec![self.root];
        while let Some(index) = pending.pop() {
            p.check()?;
            let dir = &self.dirs[index];
            indices.extend(dir.files.clone());
            pending.extend(&dir.children);
        }
        Ok(indices)
    }

    pub fn largest(&self, p: &Progress) -> io::Result<Vec<usize>> {
        let mut top = self.file_indices(p)?;
        let rank = |&i: &usize| (Reverse((self.files[i].allocated, self.files[i].size)), i);
        if top.len() > 200 {
            top.select_nth_unstable_by_key(200, rank);
            top.truncate(200);
        }
        top.sort_unstable_by_key(rank);
        Ok(top)
    }
}

#[cfg(test)]
pub fn scan(path: &Path, progress: &Progress) -> io::Result<Scan> {
    measure(&list(path, &Progress::default())?, progress)
}

/// Parents always have lower indices. Rolling totals up in reverse keeps
/// arbitrarily deep trees off the call stack.
pub fn measure(listing: &Listing, progress: &Progress) -> io::Result<Scan> {
    measure_with_cache(listing, progress, None)
}

pub fn measure_with_cache(
    listing: &Listing,
    progress: &Progress,
    cached: Option<&Scan>,
) -> io::Result<Scan> {
    let root = listing.root.clone();
    let mut dirs = Vec::new();
    // Only multi-link files need a set. Merge children bottom up so each
    // subtree counts shared data once, including links in sibling folders.
    let mut links = LinkCounts::new();
    let mut files = Vec::new();
    let mut issues = Issues::default();
    if root.kind == Kind::Folder {
        dirs.push(Directory::new(root, 0, 0));
        dirs[0].partial = listing.issues.count > 0;
    } else if root.kind == Kind::File {
        files.push(Arc::new(root));
    }
    let mut index = 0;
    while index < dirs.len() {
        progress.check()?;
        let parent = index;
        index += 1;
        let branch = dirs[parent].branch;
        let counter = listing.measuring.get(&dirs[branch].entry.path);
        dirs[parent].files = files.len()..files.len();
        // Moving above the starting folder expands the scan. Use the existing
        // subtree's file records, including link identities, for the new rollup.
        if let Some(scan) = cached
            && let Some(i) = scan.directory(&dirs[parent].entry.path)
            && let previous = &scan.dirs[i]
            && !previous.partial
            && previous.entry.identity == dirs[parent].entry.identity
            && previous.entry.modified == dirs[parent].entry.modified
        {
            for &child in &previous.children {
                let entry = scan.dirs[child].entry.clone();
                let next = dirs.len();
                dirs[parent].children.push(next);
                dirs.push(Directory::new(entry, dirs[parent].depth + 1, branch));
            }
            dirs[parent].other.clone_from(&previous.other);
            for file in &scan.files[previous.files.clone()] {
                progress.check()?;
                add_file(&mut dirs[parent], file, &mut links, parent);
                files.push(Arc::clone(file));
            }
            dirs[parent].files.end = files.len();
            let bytes = dirs[parent].size;
            if let Some(counter) = counter {
                counter.fetch_add(bytes, Relaxed);
            }
            progress.items.fetch_add(dirs[parent].count as u64, Relaxed);
            progress.bytes.fetch_add(bytes, Relaxed);
            continue;
        }
        let dir = &dirs[parent].entry.path;
        // The directory shown in Files has already been read. Reuse those
        // entries instead of issuing a second stat call for every row.
        let entries: Box<dyn Iterator<Item = io::Result<Entry>> + '_> = if parent == 0 {
            Box::new(listing.entries.iter().cloned().map(Ok))
        } else {
            match fs::read_dir(dir) {
                Ok(items) => Box::new(items.map(|item| {
                    let path = item?.path();
                    Entry::read(path.clone())
                        .map_err(|e| io::Error::new(e.kind(), format!("{} — {e}", path.display())))
                })),
                Err(error) => {
                    issues.record(dir, error);
                    dirs[parent].partial = true;
                    continue;
                }
            }
        };
        for item in entries {
            progress.check()?;
            let entry = match item {
                Ok(entry) => entry,
                Err(error) => {
                    issues.record(&dirs[parent].entry.path, error);
                    dirs[parent].partial = true;
                    continue;
                }
            };
            match entry.kind {
                Kind::Folder => {
                    let child = dirs.len();
                    dirs[parent].children.push(child);
                    dirs.push(Directory::new(
                        entry,
                        dirs[parent].depth + 1,
                        if parent == 0 { child } else { branch },
                    ));
                }
                Kind::File => {
                    add_file(&mut dirs[parent], &entry, &mut links, parent);
                    progress.items.fetch_add(1, Relaxed);
                    if let Some(counter) = counter {
                        counter.fetch_add(entry.size, Relaxed);
                    }
                    progress.bytes.fetch_add(entry.size, Relaxed);
                    files.push(Arc::new(entry));
                }
                Kind::Link | Kind::Other => dirs[parent].other.push(entry),
            }
        }
        dirs[parent].files.end = files.len();
    }
    finish(dirs, files, links, issues, None, progress)
}

type LinkCounts = HashMap<usize, HashMap<FileId, Links>>;

fn add_file(dir: &mut Directory, entry: &Entry, links: &mut LinkCounts, parent: usize) {
    dir.size = dir.size.saturating_add(entry.size);
    if let Some(bytes) = entry.allocated
        && (entry.links == 1 || (entry.links > 1 && entry.identity.is_some()))
    {
        let first = if entry.links > 1
            && let Some(id) = entry.identity
        {
            let group = links.entry(parent).or_default().entry(id).or_insert(Links {
                bytes,
                seen: 0,
                total: entry.links,
            });
            group.seen += 1;
            group.seen == 1
        } else {
            true
        };
        if first {
            dir.allocated = dir.allocated.and_then(|total| total.checked_add(bytes));
        }
    } else {
        dir.allocated = None;
    }
    dir.count += 1;
}

fn finish(
    mut dirs: Vec<Directory>,
    files: Vec<Arc<Entry>>,
    mut links: LinkCounts,
    issues: Issues,
    preserve_root: Option<usize>,
    progress: &Progress,
) -> io::Result<Scan> {
    let mut shared = HashMap::new();
    for i in (0..dirs.len()).rev() {
        progress.check()?;
        let mut children = std::mem::take(&mut dirs[i].children);
        if preserve_root.is_none() {
            children.sort_unstable_by_key(|&j| Reverse((dirs[j].allocated, dirs[j].size)));
        }
        for &child in &children {
            dirs[i].size = dirs[i].size.saturating_add(dirs[child].size);
            dirs[i].count += dirs[child].count;
            dirs[i].partial |= dirs[child].partial;
            let mut allocation = dirs[i]
                .allocated
                .zip(dirs[child].allocated)
                .and_then(|(a, b)| a.checked_add(b));
            if let Some(mut incoming) = links.remove(&child) {
                {
                    // Inside a marked folder all internal links go together.
                    // Keep just the groups that may have another name outside it.
                    let external: Vec<_> = incoming
                        .iter()
                        .filter(|(_, group)| group.seen != group.total)
                        .map(|(&id, &group)| (id, group))
                        .collect();
                    if !external.is_empty() {
                        shared.insert(child, Arc::new(external));
                    }
                }
                let set = links.entry(i).or_default();
                if incoming.len() > set.len() {
                    std::mem::swap(set, &mut incoming);
                }
                for (id, group) in incoming {
                    if let Some(existing) = set.get_mut(&id) {
                        existing.seen += group.seen;
                        allocation = allocation.and_then(|total| total.checked_sub(group.bytes));
                    } else {
                        set.insert(id, group);
                    }
                }
            }
            dirs[i].allocated = allocation;
        }
        dirs[i].children = children;
    }

    let folders = dirs
        .iter()
        .enumerate()
        .map(|(index, d)| {
            (
                d.entry.path.clone(),
                Usage {
                    directory: index,
                    size: d.size,
                    allocated: d.allocated,
                    count: d.count,
                    partial: d.partial,
                    shared: shared.remove(&index),
                },
            )
        })
        .collect();
    let mut scan = Scan {
        root: preserve_root.unwrap_or(0),
        folders: Arc::new(folders),
        dirs: Arc::new(dirs),
        files: Arc::new(files),
        top: Vec::new(),
        issues,
    };
    scan.top = scan.largest(progress)?;
    Ok(scan)
}

#[derive(Default, Clone)]
pub struct Duplicates {
    pub groups: Vec<Vec<usize>>,
    pub savings: u64,
    pub issues: Issues,
}

pub fn duplicates(scan: &Scan, progress: &Progress) -> io::Result<Duplicates> {
    let files = &scan.files;
    let mut result = Duplicates::default();
    let mut sizes = HashMap::<u64, Vec<usize>>::new();
    let mut seen = HashSet::new();
    for index in scan.file_indices(progress)? {
        progress.check()?;
        let file = &files[index];
        if file.identity.is_some_and(|id| !seen.insert(id)) {
            continue;
        }
        sizes.entry(file.size).or_default().push(index);
    }
    sizes.retain(|_, group| group.len() > 1);
    progress
        .total
        .store(sizes.values().map(|g| g.len() as u64).sum(), Relaxed);
    for candidates in sizes.into_values() {
        let mut hashes = HashMap::<u64, Vec<usize>>::new();
        for index in candidates {
            progress.check()?;
            let entry = &files[index];
            match hash_file(entry, progress) {
                Ok(hash) => hashes.entry(hash).or_default().push(index),
                Err(error) => result.issues.record(&entry.path, error),
            }
            progress.items.fetch_add(1, Relaxed);
        }
        for mut group in hashes.into_values().filter(|g| g.len() > 1) {
            group.sort_unstable_by(|&a, &b| files[a].path.cmp(&files[b].path));
            result.groups.push(group);
        }
    }
    progress.check()?;
    let savings = |group: &[usize]| files[group[0]].size * (group.len() - 1) as u64;
    result.groups.sort_unstable_by(|a, b| {
        savings(b)
            .cmp(&savings(a))
            .then_with(|| files[a[0]].path.cmp(&files[b[0]].path))
    });
    result.savings = result.groups.iter().map(|g| savings(g)).sum();
    Ok(result)
}

fn hash_file(entry: &Entry, progress: &Progress) -> io::Result<u64> {
    entry.check_current()?;
    let mut file = File::open(&entry.path)?;
    let mut hasher = twox_hash::XxHash64::with_seed(0);
    let mut buf = [0; 65536];
    loop {
        progress.check()?;
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.write(&buf[..n]);
        progress.bytes.fetch_add(n as u64, Relaxed);
    }
    Ok(hasher.finish())
}

/// A hash identifies candidates only. Compare the actual bytes and recheck
/// both paths immediately before sending a duplicate to the Trash.
pub fn verify_copy(entry: &Entry, keep: &Entry, progress: &Progress) -> io::Result<()> {
    entry.check_current()?;
    keep.check_current()?;
    let mut a = File::open(&entry.path)?;
    let mut b = File::open(&keep.path)?;
    let mut left = [0; 65536];
    let mut right = [0; 65536];
    loop {
        progress.check()?;
        let n = a.read(&mut left)?;
        if n == 0 {
            break;
        }
        b.read_exact(&mut right[..n])?;
        if left[..n] != right[..n] {
            return Err(io::Error::other("Contents differ. Both files were kept."));
        }
        progress.verified.fetch_add(n as u64, Relaxed);
    }
    if entry.size != keep.size || entry.path == keep.path {
        return Err(io::Error::other("No matching copy to keep"));
    }
    keep.check_current()?;
    entry.check_current()
}

pub fn format_size(size: u64) -> String {
    const UNITS: [&str; 7] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let mut value = size as f64;
    let mut index = 0;
    while value >= 1024.0 {
        value /= 1024.0;
        index += 1;
    }
    if index == 0 {
        format!("{size} B")
    } else {
        format!("{value:.1} {}", UNITS[index])
    }
}
