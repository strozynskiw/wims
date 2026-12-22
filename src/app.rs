use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::job::{Job, Progress, retire};
use crate::operations::{self, Action, Clipboard, Transfer, name};
use crate::scanner::{self, Duplicates, Entry, Kind, Listing, Scan, Sort};

mod prune;
mod views;
use prune::Pruned;
use views::Views;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Files,
    Tree,
    TopFiles,
    Duplicates,
}

impl Tab {
    pub const ALL: [Self; 4] = [Self::Files, Self::Tree, Self::TopFiles, Self::Duplicates];

    pub fn title(self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::Tree => "Tree",
            Self::TopFiles => "Top Files",
            Self::Duplicates => "Duplicates",
        }
    }
}

pub enum Prompt {
    Filter(String),
    NewFolder,
    Rename(Entry),
    GoTo,
}

pub enum Dialog {
    Help,
    Issues,
    Info(Entry),
    Trash { entry: Entry, keep: Option<Entry> },
    TrashMarked,
    AcrossVolumes(PathBuf),
    Input(Prompt, String),
}

#[derive(Default)]
pub struct Cursor {
    pub selected: usize,
    pub offset: usize,
}

impl Cursor {
    pub fn adjust(&mut self, len: usize, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(len.saturating_sub(1));
    }

    pub fn window(&mut self, len: usize, height: usize) -> std::ops::Range<usize> {
        self.offset = self
            .offset
            .min(self.selected)
            .min(len.saturating_sub(height))
            .max((self.selected + 1).saturating_sub(height))
            .min(len);
        self.offset..(self.offset + height).min(len)
    }
}

#[derive(Default)]
pub struct Tree {
    pub rows: Arc<Vec<usize>>,
    pub expanded: Arc<Vec<bool>>,
    pub cursor: Cursor,
}

impl Tree {
    fn build(
        dirs: &[scanner::Directory],
        root: usize,
        previous: &[bool],
        selection: Option<usize>,
        expand_all: Option<bool>,
        progress: &Progress,
    ) -> io::Result<Self> {
        let expanded = if let Some(value) = expand_all {
            vec![value; dirs.len()]
        } else if let Some(index) = selection {
            let mut toggled = previous.to_vec();
            toggled[index] ^= true;
            toggled
        } else {
            let mut initial = vec![false; dirs.len()];
            if let Some(root) = initial.get_mut(root) {
                *root = true;
            }
            initial
        };
        let mut rows = Vec::new();
        let mut cursor = Cursor::default();
        let mut stack = Vec::new();
        if !dirs.is_empty() {
            stack.push(root);
        }
        while let Some(index) = stack.pop() {
            progress.check()?;
            if selection == Some(index) {
                cursor.selected = rows.len();
            }
            rows.push(index);
            if expanded[index] {
                stack.extend(dirs[index].children.iter().rev());
            }
        }
        Ok(Self {
            rows: Arc::new(rows),
            expanded: Arc::new(expanded),
            cursor,
        })
    }
}

struct FilterRequest {
    query: String,
    hidden: bool,
    focus: Option<PathBuf>,
    sort: Sort,
    order: Option<Arc<Vec<usize>>>,
    sizes: Option<Arc<scanner::FolderSizes>>,
}

pub struct Matches {
    rows: Vec<usize>,
    selected: Option<usize>,
    order: Arc<Vec<usize>>,
}

pub struct LoadedFolder {
    listing: Arc<Listing>,
    matches: Option<Matches>,
}

impl FilterRequest {
    fn run(self, listing: &Listing, progress: &Progress) -> io::Result<Matches> {
        let sizes = self.sizes.as_deref();
        let order = match self.order {
            Some(order) => order,
            None => Arc::new(listing.order(self.sort, sizes, progress)?),
        };
        let mut rows = Vec::new();
        let mut selected = None;
        for (position, &index) in order.iter().enumerate() {
            if position % 256 == 0 {
                progress.check()?;
            }
            let filename = &listing.names[index];
            if !self.hidden && !listing.single_file && filename.starts_with('.') {
                continue;
            }
            if !self.query.is_empty() && !filename.contains(&self.query) {
                continue;
            }
            if let Some(path) = &self.focus
                && listing.entries[index].path == *path
            {
                selected = Some(rows.len());
            }
            rows.push(index);
        }
        Ok(Matches {
            rows,
            selected,
            order,
        })
    }
}

pub struct Notice {
    pub message: String,
    pub error: bool,
    at: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Navigation {
    Visit,
    Back,
    Forward,
    Refresh,
}

struct Request {
    filtering: bool,
    how: Navigation,
    focus: Option<PathBuf>,
}

fn focus_is_hidden(focus: Option<&Path>) -> bool {
    focus
        .and_then(Path::file_name)
        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
}

pub struct App {
    pub path: PathBuf,
    start: Option<PathBuf>,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    pub tab: Tab,
    pub dialog: Option<Dialog>,
    pub dialog_scroll: usize,
    pub listing: Option<Arc<Listing>>,
    pub filter_job: Option<Job<Matches>>,
    pending_filter: Option<FilterRequest>,
    pub tree_job: Option<Job<Tree>>,
    pub clipboard_job: Option<Job<Clipboard>>,
    pub selection: Option<scanner::Selection>,
    pub selection_job: Option<Job<scanner::Selection>>,
    pub listing_job: Option<Job<LoadedFolder>>,
    request: Option<Request>,
    views: Views,
    pub sort: Sort,
    pub hidden: bool,
    pub filter: String,
    pub rows: Arc<Vec<usize>>,
    pub cursor: Cursor,
    pub marked: Arc<BTreeMap<PathBuf, Entry>>,
    order: Option<Arc<Vec<usize>>>,
    // Keep an explicit selection on the same entry when the size ranking arrives.
    pinned: bool,
    pending_focus: Option<PathBuf>,
    pub clipboard: Option<Clipboard>,

    pub scan: Option<Scan>,
    requested_analysis: Option<Tab>,
    pub scan_job: Option<Job<Scan>>,
    scan_base: Option<PathBuf>,
    pub top_job: Option<Job<Vec<usize>>>,
    pub tree: Tree,
    pub top: Cursor,
    pub duplicates: Option<Arc<Duplicates>>,
    pub dup_job: Option<Job<Duplicates>>,
    pub group: usize,
    pub copy: usize,
    pub dup_offset: usize,
    pub stopped: Option<String>,
    pub action: Option<Job<String>>,
    trash_targets: Option<Arc<Vec<Entry>>>,
    prune_job: Option<Job<Pruned>>,
    removed_during_scan: Vec<scanner::Removals>,
    pub action_label: &'static str,
    action_focus: Option<PathBuf>,
    moving: bool,
    refresh_pending: bool,
    opener: Option<Job<String>>,
    pub notice: Option<Notice>,
    pub quit: bool,
}

impl App {
    pub fn new(path: PathBuf) -> Self {
        let mut app = Self {
            path: path.clone(),
            start: None,
            back: vec![],
            forward: vec![],
            tab: Tab::Files,
            dialog: None,
            dialog_scroll: 0,
            listing: None,
            filter_job: None,
            pending_filter: None,
            tree_job: None,
            clipboard_job: None,
            selection: None,
            selection_job: None,
            listing_job: None,
            request: None,
            views: Views::default(),
            sort: Sort::default(),
            hidden: true,
            filter: String::new(),
            rows: Arc::default(),
            cursor: Cursor::default(),
            marked: Arc::default(),
            order: None,
            pinned: false,
            pending_focus: None,
            clipboard: None,
            scan: None,
            requested_analysis: None,
            scan_job: None,
            scan_base: None,
            top_job: None,
            tree: Tree::default(),
            top: Cursor::default(),
            duplicates: None,
            dup_job: None,
            group: 0,
            copy: 0,
            dup_offset: 0,
            stopped: None,
            action: None,
            trash_targets: None,
            prune_job: None,
            removed_during_scan: Vec::new(),
            action_label: "",
            action_focus: None,
            moving: false,
            refresh_pending: false,
            opener: None,
            notice: None,
            quit: false,
        };
        app.load(path, Navigation::Refresh, None);
        app
    }

    fn load(&mut self, path: PathBuf, how: Navigation, focus: Option<PathBuf>) {
        if how != Navigation::Refresh {
            self.notice = None;
        }
        let request = Request {
            how,
            focus,
            filtering: false,
        };
        let cached =
            how != Navigation::Refresh && self.scan_job.is_none() && self.prune_job.is_none();
        if cached && let Some(listing) = self.views.listing(&path) {
            self.listing_job = None;
            self.request = None;
            self.accept_listing(
                LoadedFolder {
                    listing,
                    matches: None,
                },
                request,
            );
            return;
        }
        let scan = if cached { self.scan.clone() } else { None };
        let free = self.listing.as_ref().and_then(|l| l.free);
        let hidden = self.hidden || focus_is_hidden(request.focus.as_deref());
        let sort = self.sort;
        let focus = request.focus.clone();
        self.request = Some(request);
        self.listing_job = Some(Job::start(move |p| {
            let path = if let Ok(rest) = path.strip_prefix("~") {
                std::env::home_dir()
                    .ok_or_else(|| io::Error::other("Home folder unavailable"))?
                    .join(rest)
            } else {
                path
            };
            let listing = Arc::new(match &scan {
                Some(scan) => scan.listing(&path, free, p),
                None => scanner::list(&path, p),
            }?);
            // Keep the old pane visible until the new rows are sorted. A
            // cached folder should never flash an empty list or a scan prompt.
            let matches = if let Some(scan) = scan
                && scan.directory(&listing.path).is_some()
            {
                Some(
                    FilterRequest {
                        query: String::new(),
                        hidden,
                        focus,
                        sort,
                        order: None,
                        sizes: Some(scan.folders),
                    }
                    .run(&listing, p)?,
                )
            } else {
                None
            };
            Ok(LoadedFolder { listing, matches })
        }));
    }

    fn refresh(&mut self, focus: Option<PathBuf>) {
        let focus = focus.or_else(|| self.file().filter(|_| self.pinned).map(|e| e.path.clone()));
        self.load(self.path.clone(), Navigation::Refresh, focus);
    }

    fn visit(&mut self, path: PathBuf, focus: Option<PathBuf>) {
        self.load(path, Navigation::Visit, focus);
    }

    fn accept_listing(&mut self, loaded: LoadedFolder, request: Request) {
        let LoadedFolder { listing, matches } = loaded;
        let changed = self.path != listing.path;
        let pending = request.how != Navigation::Refresh
            && self.scan_job.is_some()
            && self
                .scan_base
                .as_ref()
                .is_some_and(|base| listing.path.starts_with(base));
        let index = self
            .scan
            .as_ref()
            .and_then(|s| s.directory(&listing.path))
            .filter(|_| request.how != Navigation::Refresh);
        let returning = request.focus.as_ref() == Some(&self.path);
        let previous = if index.is_some() && changed && !pending {
            let previous = self.views.take(&listing.path);
            if !request.filtering {
                self.remember_view();
            }
            previous
        } else {
            if index.is_none() {
                self.views.clear();
            }
            None
        };
        if request.how == Navigation::Back {
            self.back.pop();
            self.forward.push(self.path.clone());
        } else if request.how == Navigation::Forward {
            self.forward.pop();
            self.back.push(self.path.clone());
        } else if request.how == Navigation::Visit && changed {
            self.back.push(self.path.clone());
            if !self.forward.is_empty() {
                retire(std::mem::take(&mut self.forward));
            }
        }
        if request.how == Navigation::Visit || (changed && self.listing.is_some()) {
            self.tab = Tab::Files;
            self.requested_analysis = None;
            self.cursor = Cursor::default();
            if !request.filtering {
                self.filter.clear();
            }
        }
        self.prune_job = None;
        if !pending {
            self.removed_during_scan.clear();
        }
        self.start.get_or_insert_with(|| listing.path.clone());
        self.path = listing.path.clone();
        retire(self.listing.replace(listing));
        self.top_job = None;
        self.filter_job = None;
        self.pending_filter = None;
        self.rows = Arc::default();
        self.order = None;
        self.pending_focus = None;
        self.pinned = request.focus.is_some();
        self.clear_marks();
        if focus_is_hidden(request.focus.as_deref()) {
            self.hidden = true;
        }
        if let Some(root) = index {
            self.dup_job = None;
            self.tree_job = None;
            self.stopped = None;
            self.group = 0;
            self.copy = 0;
            self.dup_offset = 0;
            retire(self.duplicates.take());
            self.top = Cursor::default();
            if let Some(scan) = &mut self.scan {
                scan.root = root;
                scan.top.clear();
            }
            if let Some(view) = previous
                && !request.filtering
                && self.restore_view(view, request.focus.as_deref(), returning)
            {
                self.ensure_analysis();
                return;
            }
            self.build_tree();
            if !request.filtering
                && let Some(matches) = matches
            {
                self.apply_matches(matches);
                self.ensure_analysis();
                return;
            }
        } else if request.how == Navigation::Refresh && !changed && self.scan.is_some() {
            // Keep the previous snapshot navigable until its replacement arrives.
            self.dup_job = None;
            self.stopped = None;
            self.start_scan();
        } else {
            if !pending {
                self.scan_job = None;
            }
            self.dup_job = None;
            self.tree_job = None;
            let old = self.scan.take();
            if !pending
                && request.how != Navigation::Refresh
                && let Some(scan) = old.as_ref()
                && scan
                    .dirs
                    .first()
                    .is_some_and(|d| d.entry.path.starts_with(&self.path))
                && let Some(listing) = self.listing.clone()
            {
                let cached = scan.clone();
                self.scan_base = Some(self.path.clone());
                self.scan_job = Some(Job::start(move |p| {
                    scanner::measure_with_cache(&listing, p, Some(&cached))
                }));
            }
            retire((old, self.duplicates.take()));
            self.tree = Tree::default();
            self.top = Cursor::default();
            self.stopped = None;
        }
        self.filter_rows(request.focus.as_deref());
        self.ensure_analysis();
    }

    pub fn usage(&self, entry: &Entry) -> Option<scanner::Usage> {
        entry.usage(self.scan.as_ref().map(|scan| scan.folders.as_ref()))
    }

    pub fn file(&self) -> Option<&Entry> {
        self.listing
            .as_ref()?
            .entries
            .get(*self.rows.get(self.cursor.selected)?)
    }

    fn clear_marks(&mut self) {
        self.selection_job = None;
        self.selection = None;
        if !self.marked.is_empty() {
            retire(std::mem::take(&mut self.marked));
        }
    }

    fn measure_selection(&mut self) {
        self.selection = None;
        self.selection_job = None;
        if !self.marked.is_empty() {
            let marked = Arc::clone(&self.marked);
            // A refresh may leave the previous scan visible while measuring.
            let sizes = self
                .scan
                .as_ref()
                .filter(|_| self.scan_job.is_none())
                .map(|s| Arc::clone(&s.folders));
            self.selection_job = Some(Job::start(move |p| {
                scanner::Selection::measure(&marked, sizes.as_deref(), p)
            }));
        }
    }

    fn filter_rows(&mut self, focus: Option<&Path>) {
        self.pending_focus = focus.map(Path::to_owned);
        self.pending_filter = Some(FilterRequest {
            sort: self.sort,
            order: self.order.clone(),
            sizes: self.scan.as_ref().map(|s| Arc::clone(&s.folders)),
            query: self.filter.to_lowercase(),
            hidden: self.hidden,
            focus: focus.map(Path::to_owned),
        });
        // At most one running search and one latest request, even on key repeat.
        if let Some(job) = &self.filter_job {
            job.progress.cancel();
        } else {
            self.start_filter();
        }
    }

    fn start_filter(&mut self) {
        if let (Some(listing), Some(request)) = (&self.listing, self.pending_filter.take()) {
            let listing = Arc::clone(listing);
            self.filter_job = Some(Job::start(move |p| request.run(&listing, p)));
        }
    }

    fn apply_matches(&mut self, matches: Matches) {
        self.pending_focus = None;
        self.order = Some(matches.order);
        self.rows = Arc::new(matches.rows);
        if let Some(index) = matches.selected {
            self.cursor.selected = index;
        }
        self.cursor.adjust(self.rows.len(), 0);
    }

    fn start_scan(&mut self) {
        if let Some(listing) = self.listing.clone() {
            self.scan_base = Some(listing.path.clone());
            self.scan_job = Some(Job::start(move |p| scanner::measure(&listing, p)));
        }
    }

    fn ensure_analysis(&mut self) {
        if self.scan_job.is_some()
            || self.prune_job.is_some()
            || self.listing.is_none()
            || self.listing_job.is_some()
            || self.stopped.is_some()
        {
            return;
        }
        if let Some(scan) = &self.scan {
            if self.tab == Tab::TopFiles
                && self.top_job.is_none()
                && scan.top.is_empty()
                && scan.current().is_some_and(|root| root.count > 0)
            {
                let scan = scan.clone();
                self.top_job = Some(Job::start(move |p| scan.largest(p)));
            }
            if self.requested_analysis == Some(Tab::Duplicates)
                && self.duplicates.is_none()
                && self.dup_job.is_none()
            {
                let scan = scan.clone();
                self.dup_job = Some(Job::start(move |p| scanner::duplicates(&scan, p)));
            }
        } else {
            self.start_scan();
        }
    }

    fn build_tree(&mut self) {
        let Some(scan) = &self.scan else { return };
        let dirs = Arc::clone(&scan.dirs);
        let root = scan.root;
        self.tree = Tree::default();
        self.tree_job = Some(Job::start(move |p| {
            Tree::build(&dirs, root, &[], None, None, p)
        }));
    }

    fn finish_scan(&mut self, mut scan: Scan) {
        if let Some(root) = scan.directory(&self.path)
            && scan.root != root
        {
            scan.root = root;
            scan.top.clear();
        } else if self
            .scan_base
            .as_ref()
            .is_some_and(|path| path != &self.path)
            && scan.directory(&self.path).is_none()
        {
            retire(scan);
            self.start_scan();
            return;
        }
        self.views.clear();
        self.top_job = None;
        retire(self.duplicates.take());
        self.group = 0;
        self.copy = 0;
        self.top.adjust(scan.top.len(), 0);
        let rerank = self
            .listing
            .as_ref()
            .is_some_and(|l| !l.measuring.is_empty());
        retire(self.scan.replace(scan));
        self.build_tree();
        self.measure_selection();
        if rerank {
            self.order = None;
            let focus = self.pending_focus.take().or_else(|| {
                if self.pinned {
                    self.file().map(|e| e.path.clone())
                } else {
                    None
                }
            });
            self.filter_rows(focus.as_deref());
        }
        self.ensure_analysis();
    }

    pub fn busy(&self) -> bool {
        self.listing_job.is_some()
            || self.prune_job.is_some()
            || self.selection_job.is_some()
            || self.clipboard_job.is_some()
            || self.filter_job.is_some()
            || self.tree_job.is_some()
            || self.top_job.is_some()
            || self.scan_job.is_some()
            || self.dup_job.is_some()
            || self.action.is_some()
            || self.opener.is_some()
    }

    pub fn tick(&mut self) -> bool {
        let mut changed = self.busy();
        if self
            .notice
            .as_ref()
            .is_some_and(|msg| !msg.error && msg.at.elapsed() > Duration::from_secs(4))
        {
            self.notice = None;
            changed = true;
        }
        if self.prune_job.is_none()
            && let Some(result) = Job::poll(&mut self.listing_job)
            && let Some(request) = self.request.take()
        {
            match result {
                Ok(listing) => self.accept_listing(listing, request),
                Err(error) => {
                    self.fail(format!("Cannot read folder — {error}"));
                    if self.listing.is_some() {
                        self.ensure_analysis();
                    }
                }
            }
        }
        if let Some(result) = Job::poll(&mut self.filter_job) {
            if self.pending_filter.is_some() {
                self.start_filter();
            } else {
                match result {
                    Ok(matches) => self.apply_matches(matches),
                    Err(error) => {
                        self.rows = Arc::default();
                        self.fail(format!("Filter failed — {error}"));
                    }
                }
            }
        }
        if let Some(result) = Job::poll(&mut self.selection_job) {
            match result {
                Ok(selection) => self.selection = Some(selection),
                Err(error) => self.fail(format!("Cannot measure selection — {error}")),
            }
        }
        if let Some(result) = Job::poll(&mut self.clipboard_job) {
            match result {
                Ok(clip) => self.set_clipboard(clip),
                Err(error) => self.fail(error.to_string()),
            }
        }
        if let Some(result) = Job::poll(&mut self.top_job) {
            match result {
                Ok(top) => {
                    if let Some(scan) = &mut self.scan {
                        self.top.adjust(top.len(), 0);
                        scan.top = top;
                    }
                }
                Err(error) => self.fail(error.to_string()),
            }
        }
        if let Some(result) = Job::poll(&mut self.tree_job) {
            match result {
                Ok(tree) => self.tree = tree,
                Err(error) => self.fail(error.to_string()),
            }
        }
        if let Some(result) = Job::poll(&mut self.prune_job) {
            match result {
                Ok(update) => self.apply_removals(update),
                Err(error) => {
                    self.fail(format!("View update failed — {error}. Press r to refresh."))
                }
            }
        }
        if self.prune_job.is_none()
            && let Some(result) = Job::poll(&mut self.scan_job)
        {
            match result {
                Ok(scan) if !self.removed_during_scan.is_empty() => {
                    let removed = std::mem::take(&mut self.removed_during_scan);
                    self.scan_job = Some(Job::start(move |p| {
                        removed
                            .into_iter()
                            .try_fold(scan, |scan, r| Ok(r.scan(&scan, p)?.scan))
                    }));
                }
                Ok(scan) => self.finish_scan(scan),
                Err(error) => {
                    let msg = format!("Scan failed — {error}");
                    self.fail(msg.clone());
                    self.stopped = Some(msg);
                }
            }
        }
        if let Some(result) = Job::poll(&mut self.dup_job) {
            match result {
                Ok(dups) => {
                    self.copy = usize::from(!dups.groups.is_empty());
                    self.group = 0;
                    self.dup_offset = 0;
                    self.duplicates = Some(Arc::new(dups));
                }
                Err(error) => {
                    let msg = format!("Duplicate check failed — {error}");
                    self.fail(msg.clone());
                    self.stopped = Some(msg);
                }
            }
        }
        if let Some(result) = Job::poll(&mut self.opener) {
            self.report(result);
        }
        let progress = self.action.as_ref().map(|job| Arc::clone(&job.progress));
        // A pending navigation can still hold an older listing. Apply Trash
        // to the destination view after it lands so those rows cannot return.
        if (self.trash_targets.is_none() || self.listing_job.is_none())
            && let Some(result) = Job::poll(&mut self.action)
        {
            let completed = progress.as_ref().map_or(0, |p| p.items.load(Relaxed)) as usize;
            if self.moving
                && let Some(clip) = &mut self.clipboard
            {
                clip.advance(completed);
                if result.is_ok() || clip.remaining().is_empty() {
                    retire(self.clipboard.take());
                } else if result
                    .as_ref()
                    .is_err_and(|e| e.kind() == io::ErrorKind::CrossesDevices)
                    && self.dialog.is_none()
                    && !progress.as_ref().is_some_and(|p| p.cancelled())
                    && let Some(dir) = self.action_focus.as_ref().and_then(|path| path.parent())
                {
                    self.dialog = Some(Dialog::AcrossVolumes(dir.to_owned()));
                    self.notice = None;
                    if completed == 0 {
                        return true;
                    }
                }
            }
            let focus = self
                .action_focus
                .take()
                .filter(|path| result.is_ok() && path.parent() == Some(&self.path));
            match result {
                Err(error) if completed > 0 => {
                    let total = progress.as_ref().map_or(0, |p| p.total.load(Relaxed));
                    self.fail(format!("{completed}/{total} completed. {error}"));
                }
                other => self.report(other),
            }
            if let Some(targets) = self.trash_targets.take() {
                self.prune_after_trash(targets, completed);
                return true;
            }
            // Other writes can introduce new files. Rebuild those snapshots.
            self.views.clear();
            self.top_job = None;
            self.scan_job = None;
            self.dup_job = None;
            self.tree_job = None;
            retire((self.scan.take(), self.duplicates.take()));
            self.tree = Tree::default();
            self.requested_analysis = (self.tab != Tab::Files).then_some(self.tab);
            if self.listing_job.is_none() {
                if focus.is_some() {
                    self.filter.clear();
                }
                self.refresh(focus);
            } else {
                self.refresh_pending = true;
            }
        }
        if self.refresh_pending && self.listing_job.is_none() {
            self.refresh_pending = false;
            self.refresh(None);
        }
        changed
    }

    fn report(&mut self, result: io::Result<String>) {
        match result {
            Ok(msg) => self.say(msg),
            Err(error) => self.fail(error.to_string()),
        }
    }

    fn say(&mut self, message: impl Into<String>) {
        self.notice = Some(Notice {
            message: message.into(),
            error: false,
            at: Instant::now(),
        });
    }

    fn fail(&mut self, message: impl Into<String>) {
        self.notice = Some(Notice {
            message: message.into(),
            error: true,
            at: Instant::now(),
        });
    }

    pub fn selected(&self) -> Option<&Entry> {
        if self.tab == Tab::Files {
            return self.file();
        }
        let scan = self.scan.as_ref()?;
        match self.tab {
            Tab::Tree if scan.dirs.is_empty() => scan.files.first().map(AsRef::as_ref),
            Tab::Tree => Some(&scan.dirs[*self.tree.rows.get(self.tree.cursor.selected)?].entry),
            Tab::TopFiles => scan
                .files
                .get(*scan.top.get(self.top.selected)?)
                .map(AsRef::as_ref),
            Tab::Duplicates => scan
                .files
                .get(
                    *self
                        .duplicates
                        .as_ref()?
                        .groups
                        .get(self.group)?
                        .get(self.copy)?,
                )
                .map(AsRef::as_ref),
            Tab::Files => None,
        }
    }

    pub fn issue_count(&self) -> usize {
        self.issues().map(|issues| issues.count).sum()
    }

    pub fn issues(&self) -> impl Iterator<Item = &scanner::Issues> {
        [
            self.listing.as_ref().map(|l| &l.issues),
            self.scan
                .as_ref()
                .filter(|s| s.current().is_some_and(|d| d.partial))
                .map(|s| &s.issues),
            self.duplicates.as_ref().map(|d| &d.issues),
        ]
        .into_iter()
        .flatten()
    }

    fn navigate(&mut self, delta: isize) {
        match self.tab {
            Tab::Files => {
                self.cursor.adjust(self.rows.len(), delta);
                self.pinned = true;
            }
            Tab::Tree => self.tree.cursor.adjust(self.tree.rows.len(), delta),
            Tab::TopFiles => self
                .top
                .adjust(self.scan.as_ref().map_or(0, |s| s.top.len()), delta),
            Tab::Duplicates => {
                let Some(groups) = self
                    .duplicates
                    .as_ref()
                    .map(|d| &d.groups)
                    .filter(|g| !g.is_empty())
                else {
                    return;
                };
                for _ in 0..delta.unsigned_abs() {
                    if delta < 0 {
                        if self.copy > 0 {
                            self.copy -= 1;
                        } else if self.group > 0 {
                            self.group -= 1;
                            self.copy = groups[self.group].len() - 1;
                        }
                    } else if self.copy + 1 < groups[self.group].len() {
                        self.copy += 1;
                    } else if self.group + 1 < groups.len() {
                        self.group += 1;
                        self.copy = 0;
                    }
                }
            }
        }
    }

    fn tree_change(&mut self, expand_all: Option<bool>) {
        let Some(scan) = &self.scan else { return };
        let Some(&index) = self.tree.rows.get(self.tree.cursor.selected) else {
            return;
        };
        let dirs = Arc::clone(&scan.dirs);
        let root = scan.root;
        let previous = Arc::clone(&self.tree.expanded);
        self.tree_job = Some(Job::start(move |p| {
            Tree::build(&dirs, root, &previous, Some(index), expand_all, p)
        }));
    }

    fn enter(&mut self) {
        if self.tab == Tab::Tree {
            return self.tree_change(None);
        }
        let Some(entry) = self.selected() else { return };
        let path = entry.path.clone();
        if self.tab != Tab::Files {
            if let Some(parent) = path.parent() {
                self.visit(parent.to_owned(), Some(path));
            }
        } else if entry.kind == Kind::Folder || entry.kind == Kind::Link {
            self.visit(path, None);
        } else if entry.kind == Kind::File && self.opener.is_none() {
            self.opener = Some(Job::start(move |_| operations::open(&path)));
        } else {
            self.say("Cannot open this item");
        }
    }

    fn protected(&self, entry: &Entry) -> bool {
        entry.kind == Kind::Folder
            && (entry.path == self.path
                || self
                    .start
                    .as_ref()
                    .is_some_and(|path| path.starts_with(&entry.path)))
    }

    fn mark(&mut self, toggle: bool) {
        let Some(entry) = self.selected().cloned() else {
            return;
        };
        if self.protected(&entry) {
            if toggle {
                self.fail("This folder is protected");
            }
            return;
        }
        let marks = Arc::make_mut(&mut self.marked);
        if marks.contains_key(&entry.path) {
            if toggle {
                marks.remove(&entry.path);
            }
        } else {
            if entry
                .path
                .ancestors()
                .skip(1)
                .any(|p| marks.contains_key(p))
            {
                if toggle {
                    self.say("Already included in a marked folder");
                }
                return;
            }
            if entry.kind == Kind::Folder {
                // A folder replaces any nested marks. Never submit the same
                // subtree twice, even if it was marked from another view.
                let nested: Vec<_> = marks
                    .range(entry.path.clone()..)
                    .take_while(|(path, _)| path.starts_with(&entry.path))
                    .map(|(path, _)| path.clone())
                    .collect();
                for path in nested {
                    marks.remove(&path);
                }
            }
            marks.insert(entry.path.clone(), entry);
        }
        self.notice = None;
    }

    fn mark_and_move(&mut self, extend: Option<isize>) {
        if let Some(delta) = extend {
            self.mark(false);
            self.navigate(delta);
            self.mark(false);
        } else {
            self.mark(true);
            // Marking an expanded folder already includes its children. Advance
            // directly to the next peer so repeated Space presses stay useful.
            if self.tab == Tab::Tree
                && let (Some(scan), Some(entry)) = (&self.scan, self.selected())
                && self.marked.contains_key(&entry.path)
            {
                let next = self.tree.cursor.selected + 1;
                let descendants = self.tree.rows[next..]
                    .partition_point(|&i| scan.dirs[i].entry.path.starts_with(&entry.path));
                if next + descendants < self.tree.rows.len() {
                    self.tree.cursor.selected = next + descendants;
                }
            } else {
                self.navigate(1);
            }
        }
        self.measure_selection();
    }

    fn trash(&mut self) {
        if self.action.is_some() {
            return self.fail("Another change is in progress");
        }
        if self.tab != Tab::Duplicates && !self.marked.is_empty() {
            self.dialog = Some(Dialog::TrashMarked);
            return;
        }
        let Some(entry) = self.selected().cloned() else {
            return;
        };
        if self.protected(&entry) {
            return self.fail("This folder is protected");
        }
        let keep = if self.tab == Tab::Duplicates {
            if self.copy == 0 {
                return self.say("This copy is marked Keep. Select another copy.");
            }
            let (Some(scan), Some(dups)) = (&self.scan, &self.duplicates) else {
                return;
            };
            Some((*scan.files[dups.groups[self.group][0]]).clone())
        } else {
            None
        };
        self.dialog = Some(Dialog::Trash { entry, keep });
    }

    fn start_action(&mut self, action: Action, focus: Option<PathBuf>) {
        if self.action.is_some() {
            return self.fail("Another change is in progress");
        }
        let Some(root) = self.start.clone() else {
            return;
        };
        self.trash_targets = match &action {
            Action::Trash { entry, .. } => Some(Arc::new(vec![entry.clone()])),
            Action::TrashMarked(entries) => Some(Arc::clone(entries)),
            _ => None,
        };
        self.moving = matches!(&action, Action::Paste(clip, _) if clip.mode != Transfer::Copy);
        self.action_label = action.label();
        self.action_focus = focus;
        self.action = Some(Job::start(move |p| action.run(&root, p)));
        self.notice = None;
    }

    fn transfer(&mut self, mode: Transfer) {
        if self.action.is_some() && self.moving {
            return self.say("Move in progress");
        }
        self.clipboard_job = None;
        if self.tab != Tab::Duplicates && !self.marked.is_empty() {
            retire(self.clipboard.take());
            let marked = Arc::clone(&self.marked);
            self.clear_marks();
            let root = self.start.clone();
            self.clipboard_job = Some(Job::start(move |p| {
                let mut entries = Vec::with_capacity(marked.len());
                for entry in marked.values() {
                    p.check()?;
                    if entry.kind == Kind::Folder
                        && root.as_ref().is_some_and(|r| r.starts_with(&entry.path))
                    {
                        return Err(io::Error::other("This folder is protected"));
                    }
                    entries.push(entry.clone());
                }
                entries.sort_unstable_by(|a, b| a.path.cmp(&b.path));
                Ok(Clipboard::new(mode, entries))
            }));
        } else if let Some(entry) = self.selected() {
            if self.protected(entry) {
                return self.fail("This folder is protected");
            }
            self.set_clipboard(Clipboard::new(mode, vec![entry.clone()]));
        }
    }

    fn set_clipboard(&mut self, clip: Clipboard) {
        retire(self.clipboard.replace(clip));
        self.say("Choose a destination and press p to paste");
    }

    fn paste(&mut self, dir: PathBuf, verified: bool) {
        if self.clipboard_job.is_some() {
            return self.say("Preparing selection…");
        }
        let Some(mut clip) = self.clipboard.clone() else {
            return self.say("Use y to copy or x to cut first");
        };
        if verified {
            clip.mode = Transfer::VerifiedMove;
        }
        let focus = clip
            .remaining()
            .first()
            .and_then(|e| e.path.file_name())
            .map(|n| dir.join(n));
        self.start_action(Action::Paste(clip, dir), focus);
    }

    // Bracketed paste never executes commands, including confirmation keys.
    pub fn paste_text(&mut self, text: &str) {
        if let Some(Dialog::Input(prompt, input)) = &mut self.dialog {
            input.extend(text.chars().filter(|ch| !ch.is_control()));
            if matches!(prompt, Prompt::Filter(_)) {
                self.filter.clone_from(input);
                self.pinned = false;
                self.cursor = Cursor::default();
                self.filter_rows(None);
            }
        }
    }

    fn prompt(&mut self, prompt: Prompt, value: String) {
        self.notice = None;
        self.dialog = Some(Dialog::Input(prompt, value));
    }

    fn submit(&mut self, prompt: Prompt, value: String) {
        match prompt {
            Prompt::Filter(_) => {}
            Prompt::GoTo => {
                let path = if value == "~" || value.starts_with("~/") {
                    PathBuf::from(value)
                } else {
                    self.path.join(value)
                };
                self.visit(path, None);
            }
            Prompt::NewFolder | Prompt::Rename(_) => match operations::child(&self.path, &value) {
                Ok(target) => {
                    let action = if let Prompt::Rename(source) = prompt {
                        if target == source.path {
                            return self.say("Name unchanged");
                        }
                        Action::Rename(source, target.clone())
                    } else {
                        Action::NewFolder(target.clone())
                    };
                    self.start_action(action, Some(target));
                }
                Err(error) => {
                    self.prompt(prompt, value);
                    self.fail(error.to_string());
                }
            },
        }
    }

    fn dialog_key(&mut self, dialog: Dialog, key: KeyEvent, page: usize) {
        use KeyCode::*;
        match dialog {
            Dialog::AcrossVolumes(dir) => match key.code {
                Char('m') => self.paste(dir, true),
                Esc | Enter | Char('n') => self.say("Move cancelled. Originals kept."),
                _ => self.dialog = Some(Dialog::AcrossVolumes(dir)),
            },
            Dialog::Trash { entry, keep } => match key.code {
                Char('y') => self.start_action(Action::Trash { entry, keep }, None),
                Char('n') | Esc | Enter => self.say("Cancelled"),
                _ => self.dialog = Some(Dialog::Trash { entry, keep }),
            },
            Dialog::TrashMarked if key.code == Char('y') && self.selection.is_some() => {
                if let Some(selection) = self.selection.take() {
                    let action = Action::TrashMarked(Arc::new(selection.entries));
                    self.clear_marks();
                    self.start_action(action, None);
                }
            }
            Dialog::TrashMarked if matches!(key.code, Char('n') | Esc | Enter) => {
                self.say("Cancelled")
            }
            Dialog::Input(prompt, mut input) => {
                match key.code {
                    Esc => {
                        if let Prompt::Filter(old) = prompt {
                            self.filter = old;
                            self.filter_rows(None);
                        }
                        self.notice = None;
                        return;
                    }
                    Enter => return self.submit(prompt, input),
                    Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => input.clear(),
                    Char(ch) if !ch.is_control() => input.push(ch),
                    Backspace => {
                        input.pop();
                    }
                    _ => {}
                }
                if matches!(prompt, Prompt::Filter(_)) {
                    self.filter.clone_from(&input);
                    self.pinned = false;
                    self.cursor = Cursor::default();
                    self.filter_rows(None);
                }
                self.prompt(prompt, input);
            }
            _ => {
                match key.code {
                    Up | Char('k') => self.dialog_scroll = self.dialog_scroll.saturating_sub(1),
                    Down | Char('j') => self.dialog_scroll += 1,
                    PageDown => self.dialog_scroll += page,
                    PageUp => self.dialog_scroll = self.dialog_scroll.saturating_sub(page),
                    _ if matches!(dialog, Dialog::TrashMarked) => {}
                    _ => return,
                }
                self.dialog = Some(dialog);
            }
        }
    }

    fn cancel(&mut self) {
        if let Some(action) = &self.action {
            action.progress.cancel();
            self.say("Stopping after the current disk operation");
        } else if self.listing_job.take().is_some() {
            self.request = None;
            self.say("Folder read cancelled. Press r to refresh.");
            self.ensure_analysis();
        } else if self.tab != Tab::Duplicates && !self.marked.is_empty() {
            self.clear_marks();
            self.notice = None;
        } else if self.dup_job.take().is_some() || self.scan_job.take().is_some() {
            self.stopped = Some("Cancelled".into());
            self.say("Analysis cancelled. Press r to retry.");
        } else if self.clipboard_job.take().is_some() {
            self.say("Selection cancelled");
        } else if !self.marked.is_empty() {
            self.clear_marks();
            self.notice = None;
        } else if !self.filter.is_empty() {
            let focus = self.file().map(|e| e.path.clone());
            self.filter.clear();
            self.filter_rows(focus.as_deref());
        } else {
            retire(self.clipboard.take());
            self.notice = None;
        }
    }

    pub fn key(&mut self, key: KeyEvent, page: usize) {
        use KeyCode::{
            BackTab, Backspace, Char, Delete, Down, End, Enter, Esc, Home, Left, PageDown, PageUp,
            Right, Up,
        };
        if let Some(dialog) = self.dialog.take() {
            return self.dialog_key(dialog, key, page);
        }
        self.dialog_scroll = 0;
        let files = self.tab == Tab::Files;
        let folder = files && self.listing.as_ref().is_some_and(|l| !l.single_file);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == Char('q') || ctrl && key.code == Char('c') {
            if self.action.is_some() {
                self.say("File operation active. Esc to cancel before quitting.");
            } else {
                self.quit = true;
            }
            return;
        }
        match key.code {
            Esc => self.cancel(),
            Char('?') => self.dialog = Some(Dialog::Help),
            Char('!') => self.dialog = Some(Dialog::Issues),
            Char('i') => self.dialog = self.selected().cloned().map(Dialog::Info),
            Char('r') => {
                self.notice = None;
                self.refresh(None);
            }
            KeyCode::Tab | BackTab | Char('1'..='4') => {
                let index = self.tab as usize;
                self.tab = match key.code {
                    Char(n) => Tab::ALL[n as usize - '1' as usize],
                    BackTab => Tab::ALL[(index + 3) % 4],
                    _ => Tab::ALL[(index + 1) % 4],
                };
                if self.tab != Tab::Files && self.requested_analysis != Some(Tab::Duplicates) {
                    self.requested_analysis = Some(self.tab);
                }
                self.ensure_analysis();
            }
            Up | Down
                if key.modifiers.contains(KeyModifiers::SHIFT)
                    && self.tab != Tab::Duplicates
                    && self.listing_job.is_none()
                    && self.prune_job.is_none()
                    && (!files || self.filter_job.is_none())
                    && (self.tab != Tab::Tree || self.tree_job.is_none()) =>
            {
                self.mark_and_move(Some(if key.code == Up { -1 } else { 1 }));
            }
            Char('j') | Down => self.navigate(1),
            Char('k') | Up => self.navigate(-1),
            PageDown => self.navigate(page as isize),
            PageUp => self.navigate(-(page as isize)),
            Home | Char('g') => {
                if self.tab == Tab::Duplicates {
                    self.group = 0;
                    self.copy = 0;
                } else {
                    self.navigate(isize::MIN);
                }
            }
            End | Char('G') => {
                if self.tab == Tab::Duplicates {
                    if let Some(d) = &self.duplicates
                        && let Some(last) = d.groups.last()
                    {
                        self.group = d.groups.len() - 1;
                        self.copy = last.len() - 1;
                    }
                } else {
                    self.navigate(isize::MAX);
                }
            }
            Char('L') => self.prompt(Prompt::GoTo, String::new()),
            Char('/') if files => {
                if let Some(request) = &mut self.request {
                    request.filtering = true;
                }
                self.prompt(Prompt::Filter(self.filter.clone()), self.filter.clone())
            }
            _ if self.listing_job.is_some() => self.say("Reading folder…"),
            _ if self.prune_job.is_some() => self.say("Finishing Trash update…"),
            Char('s' | 'S') if folder => {
                let jump = key.code == Char('S');
                if jump {
                    self.pinned = false;
                    self.cursor = Cursor::default();
                }
                let focus = if self.pinned {
                    self.file().map(|e| e.path.clone())
                } else {
                    None
                };
                self.sort = if jump {
                    Sort::default()
                } else {
                    self.sort.next()
                };
                self.order = None;
                self.filter_rows(focus.as_deref());
            }
            _ if files && self.filter_job.is_some() => self.say("Updating matches…"),
            _ if self.tab == Tab::Tree && self.tree_job.is_some() => self.say("Updating tree…"),
            Backspace | Left | Char('h') => {
                if let Some(parent) = self.path.parent() {
                    self.visit(parent.to_owned(), Some(self.path.clone()));
                }
            }
            Char('[') => {
                if let Some(path) = self.back.last() {
                    self.load(path.clone(), Navigation::Back, Some(self.path.clone()));
                }
            }
            Char(']') => {
                if let Some(path) = self.forward.last() {
                    self.load(path.clone(), Navigation::Forward, None);
                }
            }
            Right | Char('l') if self.tab == Tab::Tree => {
                if let Some(entry) = self.selected() {
                    self.visit(entry.path.clone(), None);
                }
            }
            Enter | Right | Char('l') => self.enter(),
            Char('e') if self.tab == Tab::Tree => self.tree_change(Some(true)),
            Char('c') if self.tab == Tab::Tree => self.tree_change(Some(false)),
            Char('K') if self.tab == Tab::Duplicates => {
                if let Some(d) = &mut self.duplicates
                    && let Some(group) = Arc::make_mut(d).groups.get_mut(self.group)
                {
                    group.swap(0, self.copy);
                    self.copy = 0;
                    self.say("This copy will be kept");
                }
            }
            Char('.') if folder => {
                let focus = self.file().map(|e| e.path.clone());
                self.hidden ^= true;
                self.clear_marks();
                self.filter_rows(focus.as_deref());
            }
            Char(' ') if self.tab != Tab::Duplicates => self.mark_and_move(None),
            Char('y') => self.transfer(Transfer::Copy),
            Char('x') => self.transfer(Transfer::Move),
            Char('p') if folder => self.paste(self.path.clone(), false),
            Char('n') if folder => self.prompt(Prompt::NewFolder, String::new()),
            Char('R') if folder => {
                if let Some(file) = self.file() {
                    self.prompt(Prompt::Rename(file.clone()), name(&file.path));
                }
            }
            Char('d') | Delete => self.trash(),
            _ => {}
        }
    }
}
