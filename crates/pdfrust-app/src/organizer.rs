//! The page organizer's model: the list of pages being arranged (pages of
//! the open document and of other files), the selection, undo and redo, the
//! internal clipboard, and the geometry of the thumbnail grid. Everything
//! here is pure (no egui state, no files): `organizer_view.rs` draws it and
//! turns the user's input into these calls; nothing is written until the
//! user applies the list (`pdfrust_edit::organize`).

use std::ops::Range;
use std::path::{Path, PathBuf};

use egui::{Pos2, Rect, Vec2};
use pdfrust_edit::PageRef;

/// A document pages come from. Source 0 is the open document.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub path: PathBuf,
    pub count: usize,
    /// Made by the organizer (blank pages, pages from images): removed with
    /// the temporary folder.
    pub temp: bool,
    /// What the organizer made it of: its pages are written as new pages
    /// (`PageRef::blank`, `PageRef::image`), the temporary PDF only shows
    /// their thumbnails.
    pub made: Option<Made>,
}

/// What a source of made pages is.
#[derive(Debug, Clone, PartialEq)]
pub enum Made {
    /// Blank pages of this size (points).
    Blank((f64, f64)),
    /// One page per image, in this order, fitted as `fit` says.
    Images(Vec<PathBuf>, pdfrust_edit::ImageFit),
}

/// One page of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Item {
    pub src: usize,
    /// 0-based page of the source.
    pub page: usize,
    /// Turned by this many degrees clockwise on top of the page's own
    /// rotation (0, 90, 180, 270).
    pub rotate: i32,
    /// "Replace pages": this item takes the place of page `n` of the open
    /// document (source 0), which keeps its bookmarks, the links into it,
    /// its annotations, form fields and label, and shows this item's page
    /// (`PageRef::content_from`).
    pub keeps: Option<usize>,
}

impl Item {
    pub fn new(src: usize, page: usize, rotate: i32) -> Self {
        Self { src, page, rotate, keeps: None }
    }
}

/// Pages on the internal clipboard (they may be pasted into the organizer
/// of another document).
#[derive(Debug, Clone, PartialEq)]
pub struct ClipPage {
    pub path: PathBuf,
    pub count: usize,
    pub page: usize,
    pub rotate: i32,
    pub temp: bool,
}

#[derive(Debug, Clone)]
struct State {
    items: Vec<Item>,
    sel: Vec<bool>,
    focus: usize,
}

/// Undo steps kept.
const UNDO: usize = 200;

/// Why an operation was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Every page would be gone.
    AllPages,
    /// Nothing is selected.
    Nothing,
}

#[derive(Debug, Clone)]
pub struct Model {
    pub sources: Vec<Source>,
    pub items: Vec<Item>,
    /// Selection, one flag per item.
    pub sel: Vec<bool>,
    /// The item with the keyboard focus (also where pastes and inserts go:
    /// after it). `items.len()` when the list is empty.
    pub focus: usize,
    anchor: usize,
    undo: Vec<State>,
    redo: Vec<State>,
    original: Vec<Item>,
}

impl Model {
    /// The pages of the document at `path` (`count` pages), in order.
    pub fn new(path: &Path, count: usize) -> Self {
        let items: Vec<Item> = (0..count).map(|page| Item::new(0, page, 0)).collect();
        Self {
            sources: vec![Source { path: path.to_path_buf(), count, temp: false, made: None }],
            sel: vec![false; items.len()],
            original: items.clone(),
            items,
            focus: 0,
            anchor: 0,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The list differs from the document as it is.
    pub fn changed(&self) -> bool {
        self.items != self.original
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn selected(&self) -> Vec<usize> {
        self.sel.iter().enumerate().filter(|s| *s.1).map(|s| s.0).collect()
    }

    pub fn selection_count(&self) -> usize {
        self.sel.iter().filter(|s| **s).count()
    }

    /// What an operation works on: the selection, or the focused page.
    pub fn targets(&self) -> Vec<usize> {
        let s = self.selected();
        if s.is_empty() && self.focus < self.items.len() {
            vec![self.focus]
        } else {
            s
        }
    }

    // ------------------------------------------------------------ selection

    /// A click on item `i` (Ctrl toggles it, Shift selects the range from
    /// the last clicked item).
    pub fn click(&mut self, i: usize, ctrl: bool, shift: bool) {
        if i >= self.items.len() {
            return;
        }
        if shift {
            let (a, b) = (self.anchor.min(i), self.anchor.max(i).min(self.items.len() - 1));
            if !ctrl {
                self.sel.iter_mut().for_each(|s| *s = false);
            }
            for s in &mut self.sel[a..=b] {
                *s = true;
            }
        } else if ctrl {
            self.sel[i] = !self.sel[i];
            self.anchor = i;
        } else {
            self.sel.iter_mut().for_each(|s| *s = false);
            self.sel[i] = true;
            self.anchor = i;
        }
        self.focus = i;
    }

    /// A press on an item that starts a drag: a selected item keeps the
    /// selection (all of it is dragged), another one is selected alone.
    pub fn press(&mut self, i: usize, ctrl: bool, shift: bool) {
        if i < self.items.len() && !self.sel[i] {
            self.click(i, ctrl, shift);
        }
    }

    pub fn select_all(&mut self) {
        self.sel.iter_mut().for_each(|s| *s = true);
    }

    pub fn select_none(&mut self) {
        self.sel.iter_mut().for_each(|s| *s = false);
    }

    /// The rubber band covers `hits`: they are selected, added to `base`
    /// (the selection when the band started) with Ctrl.
    pub fn marquee(&mut self, base: &[bool], hits: &[usize], additive: bool) {
        for (i, s) in self.sel.iter_mut().enumerate() {
            *s = additive && base.get(i).copied().unwrap_or(false);
        }
        for &h in hits {
            if let Some(s) = self.sel.get_mut(h) {
                *s = true;
            }
        }
        if let Some(&h) = hits.first() {
            self.focus = h;
            self.anchor = h;
        }
    }

    /// The keyboard moved the focus to `to` (Shift: the selection grows from
    /// the anchor; else the focused page alone is selected).
    pub fn move_focus(&mut self, to: usize, shift: bool) {
        if self.items.is_empty() {
            return;
        }
        let to = to.min(self.items.len() - 1);
        if shift {
            let anchor = self.anchor;
            self.click(to, false, true);
            self.anchor = anchor;
        } else {
            self.click(to, false, false);
        }
    }

    // ------------------------------------------------------------ editing

    fn snapshot(&self) -> State {
        State { items: self.items.clone(), sel: self.sel.clone(), focus: self.focus }
    }

    fn restore(&mut self, s: State) {
        self.items = s.items;
        self.sel = s.sel;
        self.focus = s.focus.min(self.items.len());
        self.anchor = self.focus;
    }

    /// Remember the list before a change.
    fn checkpoint(&mut self) {
        self.undo.push(self.snapshot());
        if self.undo.len() > UNDO {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub fn undo(&mut self) -> bool {
        let Some(s) = self.undo.pop() else { return false };
        self.redo.push(self.snapshot());
        self.restore(s);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(s) = self.redo.pop() else { return false };
        self.undo.push(self.snapshot());
        self.restore(s);
        true
    }

    /// Turn the target pages by `degrees` clockwise.
    pub fn rotate(&mut self, degrees: i32) -> Result<(), Refused> {
        let t = self.targets();
        if t.is_empty() {
            return Err(Refused::Nothing);
        }
        self.checkpoint();
        for i in t {
            let it = &mut self.items[i];
            it.rotate = (it.rotate + degrees).rem_euclid(360);
        }
        Ok(())
    }

    /// Remove the target pages (not all of them).
    pub fn delete(&mut self) -> Result<(), Refused> {
        let t = self.targets();
        if t.is_empty() {
            return Err(Refused::Nothing);
        }
        if t.len() >= self.items.len() {
            return Err(Refused::AllPages);
        }
        self.checkpoint();
        self.remove(&t);
        Ok(())
    }

    fn remove(&mut self, t: &[usize]) {
        let first = t[0];
        for &i in t.iter().rev() {
            self.items.remove(i);
            self.sel.remove(i);
        }
        self.sel.iter_mut().for_each(|s| *s = false);
        self.focus = first.min(self.items.len().saturating_sub(1));
        self.anchor = self.focus;
        if let Some(s) = self.sel.get_mut(self.focus) {
            *s = true;
        }
    }

    /// Copies of the target pages after the last of them (the copies are
    /// selected).
    pub fn duplicate(&mut self) -> Result<(), Refused> {
        let t = self.targets();
        let Some(&last) = t.last() else { return Err(Refused::Nothing) };
        let copies: Vec<Item> = t.iter().map(|&i| self.items[i]).collect();
        self.checkpoint();
        self.insert_items(last + 1, &copies);
        Ok(())
    }

    /// Reverse the order of the selected pages (two or more) in their
    /// places, else of every page.
    pub fn reverse(&mut self) {
        let mut t = self.selected();
        if t.len() < 2 {
            t = (0..self.items.len()).collect();
        }
        if t.len() < 2 {
            return;
        }
        self.checkpoint();
        let vals: Vec<Item> = t.iter().rev().map(|&i| self.items[i]).collect();
        for (k, &i) in t.iter().enumerate() {
            self.items[i] = vals[k];
        }
    }

    /// Move the target pages before the item at `to` (`len`: the end), as a
    /// drop of dragged thumbnails. Returns whether anything moved.
    pub fn move_to(&mut self, to: usize) -> bool {
        let t = self.targets();
        if t.is_empty() {
            return false;
        }
        let mut items = self.items.clone();
        let at = pdfrust_edit::move_items(&mut items, &t, to);
        if items == self.items {
            return false;
        }
        self.checkpoint();
        self.items = items;
        self.sel = vec![false; self.items.len()];
        for k in at..at + t.len() {
            self.sel[k] = true;
        }
        self.focus = at;
        self.anchor = at;
        true
    }

    pub fn move_to_start(&mut self) -> bool {
        self.move_to(0)
    }

    pub fn move_to_end(&mut self) -> bool {
        self.move_to(self.items.len())
    }

    /// Insert `new` before index `at` (clamped); they are selected.
    pub fn insert(&mut self, at: usize, new: &[Item]) {
        if new.is_empty() {
            return;
        }
        self.checkpoint();
        self.insert_items(at, new);
    }

    fn insert_items(&mut self, at: usize, new: &[Item]) {
        let at = at.min(self.items.len());
        self.items.splice(at..at, new.iter().copied());
        self.sel = vec![false; self.items.len()];
        for s in &mut self.sel[at..at + new.len()] {
            *s = true;
        }
        self.focus = at;
        self.anchor = at;
    }

    /// The target pages replaced by `new` (put where the first of them was;
    /// one undo step).
    pub fn replace(&mut self, new: &[Item]) -> Result<(), Refused> {
        let t = self.targets();
        let Some(&at) = t.first() else { return Err(Refused::Nothing) };
        if new.is_empty() && t.len() >= self.items.len() {
            return Err(Refused::AllPages);
        }
        self.checkpoint();
        // Each new page takes the place of a replaced page of the open
        // document, in order (its bookmarks, links and fields stay with
        // it); new pages beyond them are inserted, replaced pages beyond
        // them deleted.
        let mut new: Vec<Item> = new.to_vec();
        for (n, &i) in new.iter_mut().zip(&t) {
            let old = self.items[i];
            n.keeps = old.keeps.or((old.src == 0).then_some(old.page));
        }
        for &i in t.iter().rev() {
            self.items.remove(i);
            self.sel.remove(i);
        }
        self.insert_items(at, &new);
        Ok(())
    }

    /// Where an insert goes: after the focused page (the start of an empty
    /// list).
    pub fn insert_point(&self) -> usize {
        if self.items.is_empty() { 0 } else { (self.focus + 1).min(self.items.len()) }
    }

    /// The source for `path`, added when new.
    pub fn add_source(&mut self, path: &Path, count: usize, temp: bool) -> usize {
        if let Some(i) = self.sources.iter().position(|s| s.path == path) {
            return i;
        }
        self.sources.push(Source { path: path.to_path_buf(), count, temp, made: None });
        self.sources.len() - 1
    }

    /// [`Self::add_source`] for pages the organizer made (`path`: their
    /// temporary PDF, for the thumbnails).
    pub fn add_made_source(&mut self, path: &Path, count: usize, made: Made) -> usize {
        let i = self.add_source(path, count, true);
        if self.sources[i].made.is_none() {
            self.sources[i].made = Some(made);
        }
        i
    }

    /// Pages `pages` of a source as items.
    pub fn items_of(src: usize, pages: &[usize]) -> Vec<Item> {
        pages.iter().map(|&page| Item::new(src, page, 0)).collect()
    }

    // ------------------------------------------------------------ clipboard

    pub fn copy(&self) -> Vec<ClipPage> {
        self.targets()
            .into_iter()
            .map(|i| {
                let it = self.items[i];
                let s = &self.sources[it.src];
                ClipPage { path: s.path.clone(), count: s.count, page: it.page, rotate: it.rotate, temp: s.temp }
            })
            .collect()
    }

    /// Copy, then delete the pages (not every page).
    pub fn cut(&mut self) -> Result<Vec<ClipPage>, Refused> {
        let c = self.copy();
        self.delete()?;
        Ok(c)
    }

    /// Insert clipboard pages after the focused page.
    pub fn paste(&mut self, clip: &[ClipPage]) {
        if clip.is_empty() {
            return;
        }
        let new: Vec<Item> = clip
            .iter()
            .map(|c| {
                let src = self.add_source(&c.path, c.count, c.temp);
                Item::new(src, c.page, c.rotate)
            })
            .collect();
        let at = self.insert_point();
        self.insert(at, &new);
    }

    // ------------------------------------------------------------ writing

    /// The documents to open (the open document first) and the page list
    /// of `items` for `pdfrust_edit::organize`.
    pub fn plan(&self, items: &[Item]) -> (Vec<PathBuf>, Vec<PageRef>) {
        let replaces = |it: &Item| it.keeps.is_some_and(|k| k < self.sources[0].count);
        // A made page is written as a new page (no temporary PDF is read),
        // unless it replaces a page (its content then comes from a document).
        let new_page = |it: &Item| -> Option<PageRef> {
            if replaces(it) {
                return None;
            }
            let r = match self.sources[it.src].made.as_ref()? {
                Made::Blank(size) => PageRef::blank(0, *size),
                Made::Images(files, fit) => PageRef::image(0, files.get(it.page)?.clone(), *fit),
            };
            Some(PageRef { rotate: it.rotate, ..r })
        };
        let mut used: Vec<usize> = vec![0];
        for it in items {
            if !used.contains(&it.src) && new_page(it).is_none() {
                used.push(it.src);
            }
        }
        let paths = used.iter().map(|&s| self.sources[s].path.clone()).collect();
        let index = |src: usize| used.iter().position(|&s| s == src).unwrap_or(0);
        let refs = items
            .iter()
            .map(|it| match (it.keeps, new_page(it)) {
                // The replaced page (of the open document, index 0) with
                // this item's content.
                (Some(k), _) if replaces(it) => PageRef { content_from: Some((index(it.src), it.page)), ..PageRef::turned(0, k, it.rotate) },
                (_, Some(r)) => r,
                _ => PageRef::turned(index(it.src), it.page, it.rotate),
            })
            .collect();
        (paths, refs)
    }

    /// The selection (or focused page) as items.
    pub fn target_items(&self) -> Vec<Item> {
        self.targets().into_iter().map(|i| self.items[i]).collect()
    }
}

// ------------------------------------------------------------------- grid

/// The thumbnail grid: cells of `cell` points, `gap` apart, in `cols`
/// columns, from (0, 0) of the content.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    pub cols: usize,
    pub cell: Vec2,
    pub gap: f32,
}

impl Grid {
    /// As many columns of `cell` as fit into `width`.
    pub fn fit(width: f32, cell: Vec2, gap: f32) -> Self {
        let cols = (((width - gap) / (cell.x + gap)).floor() as usize).max(1);
        Self { cols, cell, gap }
    }

    pub fn rows(&self, n: usize) -> usize {
        n.div_ceil(self.cols)
    }

    pub fn row_h(&self) -> f32 {
        self.cell.y + self.gap
    }

    /// Height of the content of `n` items.
    pub fn height(&self, n: usize) -> f32 {
        self.rows(n) as f32 * self.row_h() + self.gap
    }

    /// Cell `i`, relative to the content's top left.
    pub fn cell_rect(&self, i: usize) -> Rect {
        let (c, r) = (i % self.cols, i / self.cols);
        let min = Pos2::new(self.gap + c as f32 * (self.cell.x + self.gap), self.gap + r as f32 * self.row_h());
        Rect::from_min_size(min, self.cell)
    }

    /// The item under content point `p`.
    pub fn index_at(&self, p: Pos2, n: usize) -> Option<usize> {
        if p.x < 0.0 || p.y < 0.0 {
            return None;
        }
        let c = ((p.x - self.gap * 0.5) / (self.cell.x + self.gap)).floor() as usize;
        let r = ((p.y - self.gap * 0.5) / self.row_h()).floor() as usize;
        let i = r * self.cols + c;
        (c < self.cols && i < n && self.cell_rect(i).expand(self.gap * 0.5).contains(p)).then_some(i)
    }

    /// Where items dropped at content point `p` go: before the cell whose
    /// middle is right of `p` in its row (`n`: at the end).
    pub fn drop_at(&self, p: Pos2, n: usize) -> usize {
        if n == 0 || p.y < 0.0 {
            return 0;
        }
        let r = ((p.y - self.gap * 0.5).max(0.0) / self.row_h()).floor() as usize;
        if r >= self.rows(n) {
            return n;
        }
        let pitch = self.cell.x + self.gap;
        let c = ((p.x - self.gap + pitch * 0.5).max(0.0) / pitch).floor() as usize;
        (r * self.cols + c.min(self.cols)).min(n)
    }

    /// The insertion mark for drop index `i`: a vertical line left of cell
    /// `i` (right of the last cell of a row for the end of that row).
    pub fn drop_line(&self, i: usize, n: usize) -> (Pos2, Pos2) {
        let (rect, right) = if i < n && (i % self.cols != 0 || i == 0) {
            (self.cell_rect(i), false)
        } else if i == 0 {
            (self.cell_rect(0), false)
        } else {
            (self.cell_rect(i - 1), true)
        };
        let x = if right { rect.right() + self.gap * 0.5 } else { rect.left() - self.gap * 0.5 };
        (Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom()))
    }

    /// Items whose cells meet `r` (content space).
    pub fn hits(&self, r: Rect, n: usize) -> Vec<usize> {
        if n == 0 {
            return Vec::new();
        }
        let rows = self.visible(r.top(), r.height(), n);
        rows.filter(|&i| self.cell_rect(i).intersects(r)).collect()
    }

    /// Items in the rows between `top` and `top + height`.
    pub fn visible(&self, top: f32, height: f32, n: usize) -> Range<usize> {
        // Row r spans gap + r * row_h .. + cell.y.
        let first = (((top - self.gap - self.cell.y) / self.row_h()).floor() + 1.0).max(0.0) as usize;
        let last = ((top + height - self.gap) / self.row_h()).ceil().max(0.0) as usize;
        (first * self.cols).min(n)..(last * self.cols).min(n).max((first * self.cols).min(n))
    }

    /// The item `steps` rows down (negative: up) from `i`, kept in the list.
    pub fn vertical(&self, i: usize, steps: isize, n: usize) -> usize {
        let j = i as isize + steps * self.cols as isize;
        if j < 0 {
            i % self.cols.min(n.max(1))
        } else {
            (j as usize).min(n.saturating_sub(1))
        }
    }
}

/// How fast to scroll while dragging near the top or bottom edge: points
/// per second (negative: up), for the pointer at `y` in a view from `top`
/// to `bottom`.
pub fn edge_scroll(y: f32, top: f32, bottom: f32) -> f32 {
    const EDGE: f32 = 48.0;
    if y < top + EDGE {
        -((top + EDGE - y).min(EDGE * 2.0)) * 18.0
    } else if y > bottom - EDGE {
        (y - (bottom - EDGE)).min(EDGE * 2.0) * 18.0
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(n: usize) -> Model {
        Model::new(Path::new("a.pdf"), n)
    }

    fn pages(m: &Model) -> Vec<usize> {
        m.items.iter().map(|i| i.page).collect()
    }

    #[test]
    fn clicks_select_like_a_file_list() {
        let mut m = model(10);
        m.click(2, false, false);
        assert_eq!(m.selected(), [2]);
        m.click(5, false, true);
        assert_eq!(m.selected(), [2, 3, 4, 5]);
        m.click(8, true, false);
        assert_eq!(m.selected(), [2, 3, 4, 5, 8]);
        m.click(3, true, false);
        assert_eq!(m.selected(), [2, 4, 5, 8]);
        // Shift from the last Ctrl-clicked one, Ctrl+Shift adds.
        m.click(1, true, true);
        assert_eq!(m.selected(), [1, 2, 3, 4, 5, 8]);
        m.select_all();
        assert_eq!(m.selection_count(), 10);
        m.select_none();
        assert!(m.selected().is_empty());
        assert_eq!(m.targets(), [1], "the focused page");
        // A press on a selected page keeps the selection for the drag.
        m.click(4, false, false);
        m.click(6, true, false);
        m.press(6, false, false);
        assert_eq!(m.selected(), [4, 6]);
        m.press(0, false, false);
        assert_eq!(m.selected(), [0]);
        // Rubber band over a base selection.
        let base = m.sel.clone();
        m.marquee(&base, &[5, 6], true);
        assert_eq!(m.selected(), [0, 5, 6]);
        m.marquee(&base, &[7], false);
        assert_eq!(m.selected(), [7]);
        // Keyboard: Shift extends from the anchor.
        m.move_focus(9, true);
        assert_eq!(m.selected(), [7, 8, 9]);
        m.move_focus(20, false);
        assert_eq!((m.selected(), m.focus), (vec![9], 9));
    }

    #[test]
    fn edits_undo_and_redo() {
        let mut m = model(5);
        assert!(!m.changed());
        m.click(1, false, false);
        m.rotate(90).unwrap();
        m.rotate(-180).unwrap();
        assert_eq!(m.items[1].rotate, 270);
        assert!(m.changed());
        m.click(0, false, false);
        m.click(4, true, false);
        m.duplicate().unwrap();
        assert_eq!(pages(&m), [0, 1, 2, 3, 4, 0, 4]);
        assert_eq!(m.selected(), [5, 6], "the copies are selected");
        m.delete().unwrap();
        assert_eq!(pages(&m), [0, 1, 2, 3, 4]);
        assert!(m.changed(), "page 2 is still turned");
        m.select_all();
        assert_eq!(m.delete(), Err(Refused::AllPages));
        m.reverse();
        assert_eq!(pages(&m), [4, 3, 2, 1, 0]);
        m.select_none();
        m.click(1, false, false);
        m.click(3, true, false);
        m.reverse();
        assert_eq!(pages(&m), [4, 1, 2, 3, 0], "selected ones swap in place");
        assert!(m.undo() && m.undo());
        assert_eq!(pages(&m), [0, 1, 2, 3, 4]);
        assert!(m.redo());
        assert_eq!(pages(&m), [4, 3, 2, 1, 0]);
        while m.undo() {}
        assert!(!m.changed() && m.can_redo());
        m.rotate(90).unwrap();
        assert!(!m.can_redo(), "a new change drops the redo steps");
    }

    #[test]
    fn moving_and_inserting() {
        let mut m = model(6);
        m.click(4, false, false);
        m.click(1, true, false);
        assert!(m.move_to(0));
        assert_eq!(pages(&m), [1, 4, 0, 2, 3, 5]);
        assert_eq!(m.selected(), [0, 1]);
        assert!(!m.move_to(0), "no change, no undo step");
        assert!(m.move_to_end());
        assert_eq!(pages(&m), [0, 2, 3, 5, 1, 4]);
        m.click(2, false, false);
        let other = Path::new("b.pdf");
        let src = m.add_source(other, 3, false);
        assert_eq!((src, m.add_source(other, 3, false)), (1, 1));
        let at = m.insert_point();
        m.insert(at, &Model::items_of(src, &[0, 2]));
        assert_eq!(m.items[3], Item::new(1, 0, 0));
        assert_eq!(m.selected(), [3, 4]);
        let (paths, refs) = m.plan(&m.items);
        assert_eq!(paths, [PathBuf::from("a.pdf"), PathBuf::from("b.pdf")]);
        assert_eq!((refs[3].doc, refs[3].page), (1, 0));
        assert_eq!((refs[0].doc, refs[0].page), (0, 0));
        // Replacing the two inserted pages by one, in one undo step.
        m.replace(&Model::items_of(src, &[1])).unwrap();
        assert_eq!(m.items.len(), 7);
        assert_eq!((m.items[3], m.selected()), (Item::new(1, 1, 0), vec![3]));
        assert!(m.undo());
        assert_eq!(m.items.len(), 8);
        // Replacing pages of the document: the new page keeps the place
        // (bookmarks, links) of the replaced one.
        let mut r = model(3);
        r.click(1, false, false);
        let s = r.add_source(other, 3, false);
        r.replace(&Model::items_of(s, &[2])).unwrap();
        assert_eq!(r.items[1], Item { keeps: Some(1), ..Item::new(s, 2, 0) });
        let (_, refs) = r.plan(&r.items);
        assert_eq!((refs[1].doc, refs[1].page, refs[1].content_from), (0, 1, Some((1, 2))));
        assert_eq!(refs[0].content_from, None);
    }

    #[test]
    fn made_pages_are_written_as_new_pages() {
        let mut m = model(2);
        m.click(1, false, false);
        let blank = m.add_made_source(Path::new("tmp/blank.pdf"), 1, Made::Blank((200.0, 300.0)));
        let fit = pdfrust_edit::ImageFit::default();
        let imgs = m.add_made_source(Path::new("tmp/images.pdf"), 2, Made::Images(vec![PathBuf::from("a.png"), PathBuf::from("b.jpg")], fit));
        let at = m.insert_point();
        m.insert(at, &[Item::new(blank, 0, 90), Item::new(imgs, 1, 0)]);
        let (paths, refs) = m.plan(&m.items);
        assert_eq!(paths, [PathBuf::from("a.pdf")], "no temporary PDF is read");
        assert_eq!(refs[2].new_page, Some(pdfrust_edit::NewPage::Blank { size: (200.0, 300.0) }));
        assert_eq!(refs[2].rotate, 90);
        assert_eq!(refs[3].new_page, Some(pdfrust_edit::NewPage::Image { path: PathBuf::from("b.jpg"), fit }));
        // Replacing a page with a made one: its content comes from the
        // temporary PDF.
        let mut r = model(3);
        r.click(1, false, false);
        let s = r.add_made_source(Path::new("tmp/blank.pdf"), 1, Made::Blank((200.0, 300.0)));
        r.replace(&Model::items_of(s, &[0])).unwrap();
        let (paths, refs) = r.plan(&r.items);
        assert_eq!(paths.len(), 2);
        assert_eq!((refs[1].content_from, refs[1].new_page.clone()), (Some((1, 0)), None));
    }

    #[test]
    fn the_clipboard_works_across_documents() {
        let mut a = model(4);
        a.click(1, false, false);
        a.rotate(90).unwrap();
        a.click(2, true, false);
        let clip = a.copy();
        assert_eq!(clip.len(), 2);
        let mut b = Model::new(Path::new("b.pdf"), 2);
        b.click(0, false, false);
        b.paste(&clip);
        assert_eq!(b.items.len(), 4);
        assert_eq!(b.items[1], Item::new(1, 1, 90));
        assert_eq!(b.sources[1].path, PathBuf::from("a.pdf"));
        let (paths, refs) = b.plan(&b.items);
        assert_eq!(paths.len(), 2);
        assert_eq!((refs[1].doc, refs[1].page, refs[1].rotate), (1, 1, 90));
        // Cut takes them out (not every page).
        let cut = a.cut().unwrap();
        assert_eq!(cut, clip);
        assert_eq!(pages(&a), [0, 3]);
        a.select_all();
        assert_eq!(a.cut(), Err(Refused::AllPages));
    }

    #[test]
    fn the_grid_places_and_finds_cells() {
        let g = Grid::fit(500.0, Vec2::new(100.0, 140.0), 20.0);
        assert_eq!(g.cols, 4);
        assert_eq!(g.rows(10), 3);
        let r = g.cell_rect(5);
        assert_eq!(r.min, Pos2::new(140.0, 180.0));
        assert_eq!(g.index_at(r.center(), 10), Some(5));
        assert_eq!(g.index_at(Pos2::new(12.0, 12.0), 10), Some(0), "the gap around the first cell");
        assert_eq!(g.index_at(Pos2::new(2.0, 2.0), 10), None);
        assert_eq!(g.index_at(g.cell_rect(9).center() + Vec2::new(120.0, 0.0), 10), None, "past the last item");
        // Drops: left half of a cell goes before it, right half after it.
        assert_eq!(g.drop_at(r.center() - Vec2::new(10.0, 0.0), 10), 5);
        assert_eq!(g.drop_at(r.center() + Vec2::new(10.0, 0.0), 10), 6);
        assert_eq!(g.drop_at(Pos2::new(490.0, r.center().y), 10), 8, "the end of a row");
        assert_eq!(g.drop_at(Pos2::new(10.0, 2000.0), 10), 10);
        assert_eq!(g.drop_at(Pos2::new(10.0, -5.0), 10), 0);
        let (a, b) = g.drop_line(8, 10);
        assert!(a.x > g.cell_rect(7).right() && (a.y, b.y) == (g.cell_rect(7).top(), g.cell_rect(7).bottom()));
        assert_eq!(g.drop_line(0, 10).0.x, 10.0);
        // The rubber band and the visible rows.
        let band = Rect::from_min_max(Pos2::new(130.0, 10.0), Pos2::new(270.0, 200.0));
        assert_eq!(g.hits(band, 10), vec![1, 2, 5, 6]);
        assert_eq!(g.visible(0.0, 100.0, 10), 0..4);
        assert_eq!(g.visible(170.0, 200.0, 10), 4..10);
        assert_eq!(g.visible(0.0, 1e6, 1000), 0..1000);
        // Up and down by rows.
        assert_eq!(g.vertical(5, 1, 10), 9);
        assert_eq!(g.vertical(6, 1, 10), 9, "the last row is shorter");
        assert_eq!(g.vertical(5, -1, 10), 1);
        assert_eq!(g.vertical(1, -1, 10), 1);
        // A narrow window has one column.
        assert_eq!(Grid::fit(50.0, Vec2::new(100.0, 140.0), 20.0).cols, 1);
    }

    #[test]
    fn dragging_near_the_edges_scrolls() {
        assert_eq!(edge_scroll(300.0, 0.0, 600.0), 0.0);
        assert!(edge_scroll(10.0, 0.0, 600.0) < 0.0);
        assert!(edge_scroll(590.0, 0.0, 600.0) > 0.0);
        assert!(edge_scroll(-500.0, 0.0, 600.0) >= -96.0 * 18.0);
    }

    #[test]
    fn a_large_document_stays_cheap() {
        let mut m = model(5000);
        m.click(10, false, false);
        m.click(4000, false, true);
        assert_eq!(m.selection_count(), 3991);
        assert!(m.move_to(0));
        assert_eq!(m.items[0].page, 10);
        let g = Grid::fit(1200.0, Vec2::new(120.0, 170.0), 16.0);
        assert!(g.visible(50_000.0, 900.0, 5000).len() <= g.cols * 8);
    }
}
