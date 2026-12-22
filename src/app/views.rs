//! Recently displayed folders share the scan's indices. Dropping this small
//! history only costs a listing and sort from memory on the next visit.
use super::*;
use std::collections::VecDeque;

const RECENT_VIEWS: usize = 8;

#[derive(Default)]
pub(super) struct Views(VecDeque<View>);

pub(super) struct View {
    listing: Arc<Listing>,
    rows: Arc<Vec<usize>>,
    order: Arc<Vec<usize>>,
    sort: Sort,
    hidden: bool,
    filter: String,
    cursor: Cursor,
    pinned: bool,
    tab: Tab,
    tree: Tree,
    top: Cursor,
    largest: Vec<usize>,
    duplicates: Option<Arc<Duplicates>>,
    group: usize,
    copy: usize,
    dup_offset: usize,
}

impl Views {
    pub(super) fn listing(&self, path: &Path) -> Option<Arc<Listing>> {
        self.0
            .iter()
            .find(|v| v.listing.path == path)
            .map(|v| Arc::clone(&v.listing))
    }

    pub(super) fn take(&mut self, path: &Path) -> Option<View> {
        let index = self.0.iter().position(|v| v.listing.path == path)?;
        self.0.remove(index)
    }

    pub(super) fn clear(&mut self) {
        if !self.0.is_empty() {
            retire(std::mem::take(&mut self.0));
        }
    }
}

impl App {
    pub(super) fn remember_view(&mut self) {
        let (Some(listing), Some(order), Some(scan)) = (&self.listing, &self.order, &self.scan)
        else {
            return;
        };
        if self.filter_job.is_some() || self.tree_job.is_some() {
            return;
        }
        if self.views.0.len() == RECENT_VIEWS {
            retire(self.views.0.pop_front());
        }
        self.views.0.push_back(View {
            listing: Arc::clone(listing),
            rows: Arc::clone(&self.rows),
            order: Arc::clone(order),
            sort: self.sort,
            hidden: self.hidden,
            filter: std::mem::take(&mut self.filter),
            cursor: std::mem::take(&mut self.cursor),
            pinned: self.pinned,
            tab: self.tab,
            tree: std::mem::take(&mut self.tree),
            top: std::mem::take(&mut self.top),
            largest: scan.top.clone(),
            duplicates: self.duplicates.take(),
            group: self.group,
            copy: self.copy,
            dup_offset: self.dup_offset,
        });
    }

    pub(super) fn restore_view(
        &mut self,
        view: View,
        focus: Option<&Path>,
        returning: bool,
    ) -> bool {
        if !self
            .listing
            .as_ref()
            .is_some_and(|l| Arc::ptr_eq(&view.listing, l))
        {
            retire(view);
            return false;
        }
        self.tree = view.tree;
        self.top = view.top;
        if let Some(scan) = &mut self.scan {
            scan.top = view.largest;
        }
        self.duplicates = view.duplicates;
        self.group = view.group;
        self.copy = view.copy;
        self.dup_offset = view.dup_offset;
        if returning && view.tab == Tab::Tree {
            self.tab = Tab::Tree;
        }
        let selected = view
            .rows
            .get(view.cursor.selected)
            .map(|&i| view.listing.entries[i].path.as_path());
        let same_target = focus.is_none() || focus == selected || self.tab == Tab::Tree;
        if same_target {
            self.filter = view.filter;
            self.pinned |= view.pinned;
            self.cursor = view.cursor;
        }
        if view.sort == self.sort {
            self.order = Some(view.order);
        }
        if self.order.is_some() && self.hidden == view.hidden && same_target {
            self.rows = view.rows;
        } else {
            self.filter_rows(focus.or(selected));
        }
        true
    }
}
