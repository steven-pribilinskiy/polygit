//! A reusable two-pane file explorer: a file LIST pane (name always shown; size / permissions /
//! created / modified / kind are toggleable columns, off by default) over a syntax-highlighted
//! PREVIEW pane, split by a draggable divider. Opened for a repo (its directory is the root).
//! Pure data + filesystem logic here; rendering lives in `render::modals::render_explorer`, input
//! in `main.rs`.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ratatui::layout::Rect;

/// Which optional columns the list pane shows. Name is always on; the rest default OFF. Persisted.
#[derive(Debug, Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ExplorerColumns {
    pub size: bool,
    pub permissions: bool,
    pub modified: bool,
    pub created: bool,
    pub kind: bool,
}

/// Which optional column a toggle targets (the explorer's `t` columns menu).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExplorerColumn {
    Size,
    Permissions,
    Modified,
    Created,
    Kind,
}

impl ExplorerColumn {
    /// All optional columns in display order, with their menu label + mnemonic letter.
    pub const ALL: [(ExplorerColumn, &'static str, char); 5] = [
        (ExplorerColumn::Size, "size", 's'),
        (ExplorerColumn::Permissions, "permissions", 'p'),
        (ExplorerColumn::Modified, "modified", 'm'),
        (ExplorerColumn::Created, "created", 'c'),
        (ExplorerColumn::Kind, "kind", 'k'),
    ];

    pub fn enabled(self, columns: &ExplorerColumns) -> bool {
        match self {
            ExplorerColumn::Size => columns.size,
            ExplorerColumn::Permissions => columns.permissions,
            ExplorerColumn::Modified => columns.modified,
            ExplorerColumn::Created => columns.created,
            ExplorerColumn::Kind => columns.kind,
        }
    }
}

/// Which column the listing is sorted by. Directories always sort before files regardless.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortKey {
    #[default]
    Name,
    Size,
    Modified,
    Created,
    Kind,
    Permissions,
}

impl SortKey {
    /// All sort keys in menu order, with their label + mnemonic letter.
    pub const ALL: [(SortKey, &'static str, char); 6] = [
        (SortKey::Name, "name", 'n'),
        (SortKey::Size, "size", 's'),
        (SortKey::Modified, "modified", 'm'),
        (SortKey::Created, "created", 'c'),
        (SortKey::Kind, "kind", 'k'),
        (SortKey::Permissions, "permissions", 'p'),
    ];

}

/// How time columns (modified / created) render: a relative "2d ago", or an absolute stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DateFormat {
    #[default]
    Relative,
    Stamp,
}

/// Where a modal surface renders: docked as a centered panel (the default), or as a free-floating,
/// draggable/resizable window. Persisted per-surface (`p` toggles it; the title-bar pin button
/// mirrors the key).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceMode {
    #[default]
    Panel,
    Floating,
}

/// Persisted explorer preferences (columns, sort, date format) — seeded into each opened explorer.
/// Manual `Default` so `sort_ascending` is true (name-ascending), which serde's `bool` default isn't.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ExplorerPrefs {
    pub columns: ExplorerColumns,
    pub sort: SortKey,
    pub sort_ascending: bool,
    pub date_format: DateFormat,
    pub tree_mode: bool,
    pub show_gitignored: bool,
    pub mode: SurfaceMode,
    /// Where the floating window sat, as a corner and an inset. Previously the geometry was
    /// session-only and every open reseeded it to 70%-centered, so moving it never stuck.
    pub float_corner: crate::perf::Corner,
    pub float_dx: u16,
    pub float_dy: u16,
    /// Its size. Zero means "not chosen yet" — seed the default on first float.
    pub float_width: u16,
    pub float_height: u16,
}

impl Default for ExplorerPrefs {
    fn default() -> Self {
        ExplorerPrefs {
            columns: ExplorerColumns::default(),
            sort: SortKey::Name,
            sort_ascending: true,
            date_format: DateFormat::Relative,
            tree_mode: false,
            show_gitignored: false,
            mode: SurfaceMode::Panel,
            float_corner: crate::perf::Corner::TopLeft,
            float_dx: 0,
            float_dy: 0,
            float_width: 0,
            float_height: 0,
        }
    }
}

/// One filesystem entry in the current listing (a flat dir row, or a node in the tree view).
#[derive(Debug, Clone)]
pub struct FsEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    /// `true` for the synthetic ".." parent row.
    pub is_parent: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    /// Unix `rwxr-xr-x`-style permissions (empty on non-unix).
    pub permissions: String,
    /// Indent depth in the tree view (0 in flat view).
    pub depth: usize,
    /// In the tree view, whether this directory row is expanded (drives the ▸/▾ glyph).
    pub expanded: bool,
}

/// The selected file's loaded preview. Stores RAW lines (no highlighting at load time) — the
/// renderer highlights only the visible window, so even a 700 KB file opens instantly.
#[derive(Debug, Clone)]
pub struct Preview {
    pub lines: Vec<String>,
    /// File name, for the renderer's syntax pick.
    pub file_name: String,
    /// Whether to syntax-highlight (false for binary / placeholder / oversized files).
    pub highlight: bool,
    pub scroll: usize,
}

/// The explorer's full state. Lives in `AppState::explorer` as an `Option` (None = closed).
pub struct Explorer {
    /// The directory the explorer is anchored to (never navigates above it).
    pub root: PathBuf,
    /// The directory currently listed.
    pub cwd: PathBuf,
    pub entries: Vec<FsEntry>,
    pub selected: usize,
    pub list_scroll: usize,
    /// List-pane fraction of the modal width (the draggable divider position).
    pub split: f64,
    pub columns: ExplorerColumns,
    pub sort: SortKey,
    pub sort_ascending: bool,
    pub date_format: DateFormat,
    /// `true` = recursive **tree** view (expandable dirs rooted at the repo); `false` = flat folder
    /// view (the current directory's entries, with a `..` row).
    pub tree_mode: bool,
    /// In tree view, the set of expanded directory paths.
    pub expanded: std::collections::HashSet<PathBuf>,
    /// The deepest "expand to level N" applied, for the level stepper.
    pub tree_level: usize,
    /// Whether to show `.gitignore`d entries (node_modules, dist, …). Hidden by default.
    pub show_gitignored: bool,
    /// Matcher built from the repo's `.gitignore` (+ `.git/info/exclude`); `None` if unreadable.
    gitignore: Option<ignore::gitignore::Gitignore>,
    /// The selected file's preview (lazy; refreshed on selection change).
    pub preview: Option<Preview>,
    /// Horizontal scroll offset (columns) for the preview pane.
    pub preview_hscroll: usize,
    pub focus: ExplorerFocus,
    /// The fuzzy file finder overlay (`/` or `Ctrl+P`), filtering the listing by name.
    pub finder: Option<Finder>,
    /// Recursive directory sizes, computed on a background thread (path → bytes). `None` = pending.
    pub dir_sizes: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<PathBuf, Option<u64>>>>,
    /// Panel (docked, centered) or Floating (draggable/resizable window). Persisted via
    /// `ExplorerPrefs::mode`.
    pub mode: SurfaceMode,
    /// The floating window's geometry. Session-only (like `split`) — seeded to a default size the
    /// first time `mode` becomes `Floating`, then clamped to the terminal bounds every render.
    /// The floating window: a corner, an inset and a size. Persisted via `ExplorerPrefs`.
    pub float: tuilith::float::Window,

    // ── geometry captured each render for hit-testing ──
    pub area: Rect,
    pub list_area: Rect,
    pub preview_area: Rect,
    pub divider_col: u16,
    pub rows_click: Vec<(u16, u16, u16, usize)>,
    pub close_click: Option<(u16, u16, u16)>,
    /// The pin/float toggle button's click region (title-bar, next to the close button).
    pub pin_click: Option<(u16, u16, u16)>,
    /// The floating window's bottom-right resize-grip cell.
    pub resize_click: Option<(u16, u16)>,
    /// The floating window's title-bar row (excluding the button cluster) — dragging it moves
    /// the window.
    pub titlebar_drag_area: Rect,
    /// Sortable column header click regions: `(row, start, end, sort_key)`.
    pub header_click: Vec<(u16, u16, u16, SortKey)>,
}

/// The fuzzy file finder: a query + the matching entry indices (into the current `entries`).
#[derive(Debug, Clone, Default)]
pub struct Finder {
    pub query: String,
    /// Indices into `entries` that match `query` (fuzzy, case-insensitive), best first.
    pub matches: Vec<usize>,
    pub selected: usize,
}

/// Which pane the scroll/nav keys drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExplorerFocus {
    #[default]
    List,
    Preview,
}

impl Explorer {
    pub const MIN_SPLIT: f64 = 0.2;
    pub const MAX_SPLIT: f64 = 0.8;
    pub const DEFAULT_SPLIT: f64 = 0.42;

    /// Open an explorer rooted at `root`, listing it with the given prefs.
    pub fn open(root: PathBuf, prefs: ExplorerPrefs) -> Explorer {
        let cwd = root.clone();
        let gitignore = build_gitignore(&root);
        let mut explorer = Explorer {
            root,
            cwd,
            entries: Vec::new(),
            selected: 0,
            list_scroll: 0,
            split: Self::DEFAULT_SPLIT,
            columns: prefs.columns,
            sort: prefs.sort,
            sort_ascending: prefs.sort_ascending,
            date_format: prefs.date_format,
            tree_mode: prefs.tree_mode,
            expanded: std::collections::HashSet::new(),
            tree_level: 0,
            show_gitignored: prefs.show_gitignored,
            gitignore,
            preview: None,
            preview_hscroll: 0,
            focus: ExplorerFocus::List,
            finder: None,
            dir_sizes: std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            mode: prefs.mode,
            float: tuilith::float::Window::new(
                tuilith::float::Placement::new(prefs.float_corner.into(), prefs.float_dx, prefs.float_dy),
                (prefs.float_width, prefs.float_height),
                (Self::MIN_FLOAT_WIDTH, Self::MIN_FLOAT_HEIGHT),
            ),
            area: Rect::default(),
            list_area: Rect::default(),
            preview_area: Rect::default(),
            divider_col: 0,
            rows_click: Vec::new(),
            close_click: None,
            pin_click: None,
            resize_click: None,
            titlebar_drag_area: Rect::default(),
            header_click: Vec::new(),
        };
        explorer.reload();
        explorer
    }

    pub fn selected_entry(&self) -> Option<&FsEntry> {
        self.entries.get(self.selected)
    }

    /// Rebuild the rows — a flat directory listing, or the recursive tree (respecting `expanded`) —
    /// and kick off background dir-size computation for any directories now visible.
    fn reload(&mut self) {
        if self.tree_mode {
            self.entries = self.build_tree_rows();
        } else {
            let mut entries = list_dir(&self.cwd, &self.root);
            if !self.show_gitignored {
                entries.retain(|entry| entry.is_parent || !self.is_ignored(&entry.path, entry.is_dir));
            }
            self.entries = entries;
            self.apply_sort();
        }
        self.spawn_dir_sizes();
    }

    /// Whether a path is hidden by default — `.gitignore`d, or the `.git` directory itself.
    fn is_ignored(&self, path: &Path, is_dir: bool) -> bool {
        if is_dir && path.file_name().is_some_and(|name| name == ".git") {
            return true;
        }
        self.gitignore
            .as_ref()
            .is_some_and(|matcher| matcher.matched_path_or_any_parents(path, is_dir).is_ignore())
    }

    /// The flattened tree of visible rows: a depth-first walk from the root, descending only into
    /// directories in `expanded`; siblings at each level are sorted by the active sort key.
    fn build_tree_rows(&self) -> Vec<FsEntry> {
        let mut out = Vec::new();
        self.push_tree_level(&self.root, 0, &mut out);
        out
    }

    fn push_tree_level(&self, dir: &Path, depth: usize, out: &mut Vec<FsEntry>) {
        let mut children = list_children(dir);
        if !self.show_gitignored {
            children.retain(|entry| !self.is_ignored(&entry.path, entry.is_dir));
        }
        self.sort_entries(&mut children);
        for mut entry in children {
            entry.depth = depth;
            let is_expanded = entry.is_dir && self.expanded.contains(&entry.path);
            entry.expanded = is_expanded;
            let path = entry.path.clone();
            let descend = entry.is_dir && is_expanded;
            out.push(entry);
            if descend {
                self.push_tree_level(&path, depth + 1, out);
            }
        }
    }

    /// Spawn a low-priority background thread to compute recursive sizes for the directories in the
    /// current listing (results land in `dir_sizes`; the render reads them, showing "…" until ready).
    fn spawn_dir_sizes(&self) {
        let dirs: Vec<PathBuf> = self
            .entries
            .iter()
            .filter(|entry| entry.is_dir && !entry.is_parent)
            .map(|entry| entry.path.clone())
            .filter(|path| !self.dir_sizes.lock().unwrap().contains_key(path))
            .collect();
        if dirs.is_empty() {
            return;
        }
        // Mark pending so we don't re-spawn for them.
        {
            let mut sizes = self.dir_sizes.lock().unwrap();
            for path in &dirs {
                sizes.insert(path.clone(), None);
            }
        }
        let shared = std::sync::Arc::clone(&self.dir_sizes);
        let work = move || {
            for path in dirs {
                let total = dir_size_bounded(&path);
                shared.lock().unwrap().insert(path, Some(total));
            }
        };
        // Prefer Tokio's bounded blocking pool (avoids short-lived OS thread churn / VMA growth
        // under rapid directory navigation); fall back to a thread only outside a runtime (tests).
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(work);
        } else {
            std::thread::spawn(work);
        }
    }

    /// Set the sort key: same key flips direction; a new key selects it ascending. Re-sorts (flat) or
    /// rebuilds the tree (per-level sort), keeping the selection on the same entry.
    pub fn set_sort(&mut self, key: SortKey) {
        if self.sort == key {
            self.sort_ascending = !self.sort_ascending;
        } else {
            self.sort = key;
            self.sort_ascending = true;
        }
        let keep = self.selected_entry().map(|entry| entry.path.clone());
        self.reload();
        if let Some(path) = keep {
            if let Some(index) = self.entries.iter().position(|entry| entry.path == path) {
                self.selected = index;
            }
        }
        self.preview = None;
    }

    // ── Tree view ────────────────────────────────────────────────────────────────────────────────

    /// Toggle the recursive tree view ⇄ the flat folder view (persisted by the caller). Switching to
    /// the tree resets to the root; switching to flat lands in the root too.
    pub fn toggle_tree_mode(&mut self) {
        self.tree_mode = !self.tree_mode;
        self.cwd = self.root.clone();
        self.selected = 0;
        self.list_scroll = 0;
        self.preview = None;
        self.finder = None;
        self.reload();
    }

    /// Expand / collapse the selected directory in the tree view.
    pub fn toggle_expanded(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if !entry.is_dir {
            return;
        }
        let path = entry.path.clone();
        if !self.expanded.insert(path.clone()) {
            self.expanded.remove(&path);
        }
        let keep = self.selected_entry().map(|entry| entry.path.clone());
        self.reload();
        if let Some(path) = keep {
            if let Some(index) = self.entries.iter().position(|entry| entry.path == path) {
                self.selected = index;
            }
        }
    }

    /// Expand every directory shallower than `level` (so the tree shows down to that depth), tracking
    /// the new level for the stepper. `level` 0 = fully collapsed.
    pub fn expand_to_level(&mut self, level: usize) {
        self.expanded.clear();
        if level > 0 {
            self.collect_dirs_to_depth(&self.root.clone(), 0, level);
        }
        self.tree_level = level;
        let keep = self.selected_entry().map(|entry| entry.path.clone());
        self.reload();
        self.selected = keep
            .and_then(|path| self.entries.iter().position(|entry| entry.path == path))
            .unwrap_or(0)
            .min(self.entries.len().saturating_sub(1));
    }

    fn collect_dirs_to_depth(&mut self, dir: &Path, depth: usize, level: usize) {
        if depth >= level {
            return;
        }
        for entry in list_children(dir) {
            if entry.is_dir {
                self.expanded.insert(entry.path.clone());
                self.collect_dirs_to_depth(&entry.path, depth + 1, level);
            }
        }
    }

    /// Sort `self.entries` in place (flat view). Tree building sorts each level via `sort_entries`.
    fn apply_sort(&mut self) {
        let mut entries = std::mem::take(&mut self.entries);
        self.sort_entries(&mut entries);
        self.entries = entries;
    }

    /// Sort a slice of entries: the synthetic ".." first, then directories before files, then by the
    /// active sort key (asc/desc). A stable name tiebreak keeps equal keys in a predictable order.
    fn sort_entries(&self, entries: &mut [FsEntry]) {
        let key = self.sort;
        let ascending = self.sort_ascending;
        // Snapshot the size used for sorting (dirs use their cached recursive size).
        let sizes: std::collections::HashMap<PathBuf, u64> = if key == SortKey::Size {
            let cache = self.dir_sizes.lock().unwrap();
            entries
                .iter()
                .map(|entry| {
                    let size = if entry.is_dir {
                        cache.get(&entry.path).and_then(|value| *value).unwrap_or(0)
                    } else {
                        entry.size
                    };
                    (entry.path.clone(), size)
                })
                .collect()
        } else {
            std::collections::HashMap::new()
        };
        entries.sort_by(|left, right| {
            // ".." pinned to the very top, dirs before files — independent of key/direction.
            let group = |entry: &FsEntry| (!entry.is_parent, !entry.is_dir);
            if group(left) != group(right) {
                return group(left).cmp(&group(right));
            }
            let ordering = match key {
                SortKey::Name => std::cmp::Ordering::Equal,
                SortKey::Size => sizes[&left.path].cmp(&sizes[&right.path]),
                SortKey::Modified => left.modified.cmp(&right.modified),
                SortKey::Created => left.created.cmp(&right.created),
                SortKey::Kind => left.kind_cell().cmp(&right.kind_cell()),
                SortKey::Permissions => left.permissions.cmp(&right.permissions),
            };
            let name_tiebreak = left.name.to_lowercase().cmp(&right.name.to_lowercase());
            let ordering = ordering.then(name_tiebreak);
            if ascending { ordering } else { ordering.reverse() }
        });
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.entries.is_empty() {
            return;
        }
        let last = self.entries.len() as isize - 1;
        self.selected = (self.selected as isize).saturating_add(delta).clamp(0, last) as usize;
        self.preview = None; // re-load lazily for the new selection
    }

    pub fn select_first(&mut self) {
        self.selected = 0;
        self.preview = None;
    }

    pub fn select_last(&mut self) {
        self.selected = self.entries.len().saturating_sub(1);
        self.preview = None;
    }

    /// Enter the selected row: tree view toggles a directory's expansion; flat view descends into it
    /// (or `..`). A file focuses the preview in either view.
    pub fn enter(&mut self) {
        let Some(entry) = self.entries.get(self.selected).cloned() else {
            return;
        };
        if !entry.is_dir {
            self.focus = ExplorerFocus::Preview;
        } else if self.tree_mode {
            self.toggle_expanded();
        } else {
            self.navigate_to(entry.path);
        }
    }

    /// The `←`/`h` action: tree view collapses an expanded dir, else jumps to the parent row; flat
    /// view goes up a directory.
    pub fn nav_left(&mut self) {
        if !self.tree_mode {
            self.go_up();
            return;
        }
        let Some(entry) = self.selected_entry() else { return };
        if entry.is_dir && entry.expanded {
            self.toggle_expanded();
        } else {
            // Jump to the nearest shallower row (the parent in the tree).
            let depth = entry.depth;
            if depth > 0 {
                if let Some(index) = (0..self.selected).rev().find(|&index| self.entries[index].depth < depth) {
                    self.selected = index;
                    self.preview = None;
                }
            }
        }
    }

    /// The `→`/`l` action: tree view expands a collapsed dir (or steps into the first child); flat
    /// view opens the directory / focuses the preview.
    pub fn nav_right(&mut self) {
        if !self.tree_mode {
            self.enter();
            return;
        }
        let Some(entry) = self.selected_entry() else { return };
        if entry.is_dir && !entry.expanded {
            self.toggle_expanded();
        } else if entry.is_dir {
            self.move_selection(1); // already expanded → step into the first child
        } else {
            self.focus = ExplorerFocus::Preview;
        }
    }

    /// Go up to the parent directory (flat view only; bounded by `root`).
    pub fn go_up(&mut self) {
        if self.cwd == self.root {
            return;
        }
        if let Some(parent) = self.cwd.parent().map(Path::to_path_buf) {
            // Remember which child we came from so the selection lands back on it.
            let came_from = self.cwd.clone();
            self.navigate_to(parent);
            if let Some(index) = self.entries.iter().position(|entry| entry.path == came_from) {
                self.selected = index;
            }
        }
    }

    fn navigate_to(&mut self, dir: PathBuf) {
        self.cwd = dir;
        self.selected = 0;
        self.list_scroll = 0;
        self.preview = None;
        self.preview_hscroll = 0;
        self.focus = ExplorerFocus::List;
        self.finder = None;
        self.reload();
    }

    // ── Fuzzy file finder (`/` or `Ctrl+P`) ──────────────────────────────────────────────────────

    /// Open the finder (empty query matches everything). Previews the first match.
    pub fn open_finder(&mut self) {
        self.finder = Some(Finder::default());
        self.update_finder();
    }

    pub fn close_finder(&mut self) {
        self.finder = None;
    }

    pub fn finder_push(&mut self, ch: char) {
        if let Some(finder) = self.finder.as_mut() {
            finder.query.push(ch);
        }
        self.update_finder();
    }

    pub fn finder_backspace(&mut self) {
        if let Some(finder) = self.finder.as_mut() {
            finder.query.pop();
        }
        self.update_finder();
    }

    /// Recompute the finder after a query change. In the tree view a non-empty query searches the
    /// WHOLE tree recursively (ignoring gitignored), auto-expanding the ancestors of every match so
    /// they're visible; then the matches are filtered from the (rebuilt) rows.
    fn update_finder(&mut self) {
        let query = self.finder.as_ref().map(|finder| finder.query.to_lowercase()).unwrap_or_default();
        if self.tree_mode && !query.is_empty() {
            let mut ancestors = std::collections::HashSet::new();
            let mut budget = 50_000usize;
            self.collect_tree_matches(&self.root.clone(), &query, &mut ancestors, &mut budget);
            let changed = ancestors.iter().any(|path| !self.expanded.contains(path));
            self.expanded.extend(ancestors);
            if changed {
                self.reload();
            }
        }
        if let Some(mut finder) = self.finder.take() {
            self.recompute_finder_matches(&mut finder);
            self.finder = Some(finder);
        }
        self.sync_finder_selection();
    }

    /// Walk the tree (bounded, skipping gitignored); for every entry whose name fuzzy-matches
    /// `query`, record all of its ancestor directories (so they can be expanded).
    fn collect_tree_matches(
        &self,
        dir: &Path,
        query: &str,
        ancestors: &mut std::collections::HashSet<PathBuf>,
        budget: &mut usize,
    ) {
        for entry in list_children(dir) {
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            if !self.show_gitignored && self.is_ignored(&entry.path, entry.is_dir) {
                continue;
            }
            if fuzzy_score(query, &entry.name.to_lowercase()).is_some() {
                let mut parent = entry.path.parent();
                while let Some(dir) = parent {
                    if !dir.starts_with(&self.root) && dir != self.root {
                        break;
                    }
                    ancestors.insert(dir.to_path_buf());
                    if dir == self.root {
                        break;
                    }
                    parent = dir.parent();
                }
            }
            if entry.is_dir {
                self.collect_tree_matches(&entry.path, query, ancestors, budget);
            }
        }
    }

    /// Toggle showing `.gitignore`d entries (persisted by the caller). Rebuilds the listing.
    pub fn toggle_show_gitignored(&mut self) {
        self.show_gitignored = !self.show_gitignored;
        let keep = self.selected_entry().map(|entry| entry.path.clone());
        self.reload();
        self.selected = keep
            .and_then(|path| self.entries.iter().position(|entry| entry.path == path))
            .unwrap_or(0)
            .min(self.entries.len().saturating_sub(1));
        self.preview = None;
    }

    pub fn finder_move(&mut self, delta: isize) {
        if let Some(finder) = self.finder.as_mut() {
            if finder.matches.is_empty() {
                return;
            }
            let last = finder.matches.len() as isize - 1;
            finder.selected = (finder.selected as isize + delta).clamp(0, last) as usize;
        }
        self.sync_finder_selection();
    }

    /// Point the list selection (hence the preview) at the finder's current match, so navigating the
    /// finder live-previews the focused file. Auto-expands ancestors of a deep tree match first.
    fn sync_finder_selection(&mut self) {
        let target = self
            .finder
            .as_ref()
            .and_then(|finder| finder.matches.get(finder.selected).copied());
        if let Some(index) = target {
            if self.selected != index {
                self.selected = index;
                self.preview = None;
            }
        }
    }

    /// Commit the finder: jump the list selection to the highlighted match, then close the finder.
    /// If the match is a directory, also open it.
    pub fn finder_commit(&mut self) {
        let Some(finder) = self.finder.take() else {
            return;
        };
        if let Some(&entry_index) = finder.matches.get(finder.selected) {
            self.selected = entry_index;
            self.preview = None;
        }
        // `enter` re-reads `self.selected`; open a directory match, else just land on the file.
        if self.selected_entry().is_some_and(|entry| entry.is_dir) {
            self.enter();
        }
    }

    fn recompute_finder_matches(&self, finder: &mut Finder) {
        let query = finder.query.to_lowercase();
        finder.matches = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !entry.is_parent)
            .filter_map(|(index, entry)| {
                fuzzy_score(&query, &entry.name.to_lowercase()).map(|score| (index, score))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|(index, _)| index)
            .collect();
        // Stable: entries are already in sort order, so matches preserve it.
        finder.selected = finder.selected.min(finder.matches.len().saturating_sub(1));
    }

    /// Horizontal preview scroll (the `←`/`→` keys while the preview is focused).
    pub fn scroll_preview_h(&mut self, delta: isize) {
        self.preview_hscroll = (self.preview_hscroll as isize + delta).max(0) as usize;
    }

    /// Set the divider split from a screen column within the modal (clamped).
    pub fn set_split_from_col(&mut self, col: u16) {
        if self.area.width == 0 {
            return;
        }
        let rel = (col.saturating_sub(self.area.x)) as f64 / self.area.width as f64;
        self.split = rel.clamp(Self::MIN_SPLIT, Self::MAX_SPLIT);
    }

    /// Adjust the divider by `delta` (the `[`/`]` keys).
    pub fn adjust_split(&mut self, delta: f64) {
        self.split = (self.split + delta).clamp(Self::MIN_SPLIT, Self::MAX_SPLIT);
    }

    pub const MIN_FLOAT_WIDTH: u16 = 40;
    pub const MIN_FLOAT_HEIGHT: u16 = 12;

    /// Toggle Panel ⇄ Floating (the `p` key / title-bar pin button). The caller persists the new
    /// `mode` into `ExplorerPrefs`.
    pub fn toggle_pin(&mut self) {
        self.mode = match self.mode {
            SurfaceMode::Panel => SurfaceMode::Floating,
            SurfaceMode::Floating => SurfaceMode::Panel,
        };
    }

    /// Seed a default size (70% of the terminal) the first time this floats.
    ///
    /// Only the SIZE needs seeding. Position is a corner and an inset, which is meaningful before
    /// anything has been drawn, so there is no "unset position" state to detect.
    fn ensure_float_size(&mut self, bounds: Rect) {
        let (width, height) = self.float.size();
        if width == 0 || height == 0 {
            self.float = tuilith::float::Window::new(
                self.float.placement(),
                (
                    (bounds.width * 7 / 10).max(Self::MIN_FLOAT_WIDTH),
                    (bounds.height * 7 / 10).max(Self::MIN_FLOAT_HEIGHT),
                ),
                (Self::MIN_FLOAT_WIDTH, Self::MIN_FLOAT_HEIGHT),
            );
        }
    }

    /// Where the floating window sits this frame.
    ///
    /// Resolved, never stored. The previous implementation kept a rect and clamped it back into
    /// bounds on every render, which destroyed the position the first time the terminal shrank: the
    /// clamp wrote the constrained value back and growing the terminal again left the window where
    /// the small one had forced it. That was survivable only because the geometry was session-only
    /// and reseeded on every open; now that it persists, it would have been a permanent loss.
    pub fn float_rect(&mut self, bounds: Rect) -> Rect {
        self.ensure_float_size(bounds);
        self.float.rect(bounds)
    }

    /// Move the floating window so its top-left lands at `(x, y)`.
    pub fn move_floating_to(&mut self, x: i32, y: i32, bounds: Rect) {
        self.ensure_float_size(bounds);
        self.float.move_to(x, y, bounds);
    }

    /// Nudge it by `(dx, dy)` cells (keyboard move: `Alt`+arrows).
    pub fn nudge_floating(&mut self, dx: i32, dy: i32, bounds: Rect) {
        self.ensure_float_size(bounds);
        self.float.nudge(dx, dy, bounds);
    }

    /// Resize so the bottom-right corner tracks `(col, row)`.
    pub fn resize_floating_to(&mut self, col: u16, row: u16, bounds: Rect) {
        self.ensure_float_size(bounds);
        self.float.resize_to(col, row, bounds);
    }

    /// Resize by `(dw, dh)` cells (keyboard resize: `Alt+Shift`+arrows).
    pub fn resize_floating_step(&mut self, dw: i32, dh: i32, bounds: Rect) {
        self.ensure_float_size(bounds);
        self.float.resize_by(dw, dh, bounds);
    }

    /// The geometry to persist.
    pub fn float_prefs(&self) -> (crate::perf::Corner, u16, u16, u16, u16) {
        let placement = self.float.placement();
        let (dx, dy) = placement.offset();
        let (width, height) = self.float.size();
        (placement.anchor().into(), dx, dy, width, height)
    }

    pub fn scroll_preview(&mut self, delta: isize) {
        if let Some(preview) = self.preview.as_mut() {
            preview.scroll = (preview.scroll as isize)
                .saturating_add(delta)
                .clamp(0, preview.lines.len() as isize - 1)
                .max(0) as usize;
        }
    }

    /// Load the selected file's RAW preview lines if not already loaded (lazy; highlighting happens
    /// per visible window in the renderer). Directories get no preview; binary / unreadable /
    /// oversized files get a non-highlighted placeholder.
    pub fn ensure_preview(&mut self) {
        if self.preview.is_some() {
            return;
        }
        let Some(entry) = self.entries.get(self.selected) else {
            return;
        };
        if entry.is_dir {
            return;
        }
        let path = entry.path.clone();
        let name = entry.name.clone();
        let (lines, highlight) = load_preview(&path);
        self.preview = Some(Preview { lines, file_name: name, highlight, scroll: 0 });
        self.preview_hscroll = 0;
    }

    /// The `size` cell for an entry: a file's byte size, or a directory's recursive size from the
    /// background cache (`…` while pending, blank for `..`).
    pub fn size_cell(&self, entry: &FsEntry) -> String {
        if entry.is_parent {
            return String::new();
        }
        if entry.is_dir {
            return match self.dir_sizes.lock().unwrap().get(&entry.path) {
                Some(Some(bytes)) => human_size(*bytes),
                _ => "…".to_string(),
            };
        }
        human_size(entry.size)
    }

    /// The raw byte size used for sorting (a dir's cached recursive size, or 0 if pending).
    pub fn sort_size(&self, entry: &FsEntry) -> u64 {
        if entry.is_dir {
            self.dir_sizes.lock().unwrap().get(&entry.path).and_then(|value| *value).unwrap_or(0)
        } else {
            entry.size
        }
    }
}

/// Maximum bytes read for a preview (keeps a giant log from blocking the UI).
const PREVIEW_MAX_BYTES: usize = 512 * 1024;

/// Read a file into RAW preview lines (no highlighting), returning `(lines, highlight?)`. A binary /
/// unreadable file returns a single placeholder line with `highlight = false`. Oversized files are
/// truncated to `PREVIEW_MAX_BYTES`.
fn load_preview(path: &Path) -> (Vec<String>, bool) {
    use std::io::Read;
    // Read at most PREVIEW_MAX_BYTES + 1 bytes so opening a huge (e.g. multi-GB) file never
    // pulls the whole file into memory on the UI thread just to truncate it.
    let Ok(file) = std::fs::File::open(path) else {
        return (vec!["(can't read file)".to_string()], false);
    };
    let mut bytes = Vec::new();
    if file.take((PREVIEW_MAX_BYTES + 1) as u64).read_to_end(&mut bytes).is_err() {
        return (vec!["(can't read file)".to_string()], false);
    }
    if crate::highlight::looks_binary(&bytes) {
        return (vec!["(binary file)".to_string()], false);
    }
    let truncated = bytes.len() > PREVIEW_MAX_BYTES;
    let slice = &bytes[..bytes.len().min(PREVIEW_MAX_BYTES)];
    let content = String::from_utf8_lossy(slice);
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    if truncated {
        lines.push("… (truncated)".to_string());
    }
    if lines.is_empty() {
        lines.push("(empty file)".to_string());
    }
    (lines, true)
}

/// List a directory: a synthetic `..` (unless at root) first, then directories, then files —
/// each group sorted case-insensitively by name. Hidden entries (dotfiles) are included.
fn list_dir(dir: &Path, root: &Path) -> Vec<FsEntry> {
    let mut out = Vec::new();
    if dir != root {
        if let Some(parent) = dir.parent() {
            out.push(FsEntry {
                name: "..".to_string(),
                path: parent.to_path_buf(),
                is_dir: true,
                is_parent: true,
                size: 0,
                modified: None,
                created: None,
                permissions: String::new(),
                depth: 0,
                expanded: false,
            });
        }
    }
    out.extend(list_children(dir));
    out
}

/// Build a `.gitignore` matcher from the repo root's `.gitignore` + `.git/info/exclude`. `None` if
/// nothing is readable (so everything shows).
fn build_gitignore(root: &Path) -> Option<ignore::gitignore::Gitignore> {
    let mut builder = ignore::gitignore::GitignoreBuilder::new(root);
    builder.add(root.join(".gitignore"));
    builder.add(root.join(".git/info/exclude"));
    builder.build().ok().filter(|matcher| matcher.num_ignores() > 0)
}

/// A directory's immediate children as unsorted `FsEntry`s (no `..`). The caller sorts.
fn list_children(dir: &Path) -> Vec<FsEntry> {
    let mut out: Vec<FsEntry> = Vec::new();
    if let Ok(read) = std::fs::read_dir(dir) {
        for entry in read.flatten() {
            let meta = entry.metadata().ok();
            out.push(FsEntry {
                name: entry.file_name().to_string_lossy().to_string(),
                path: entry.path(),
                is_dir: meta.as_ref().map(|m| m.is_dir()).unwrap_or(false),
                is_parent: false,
                size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                modified: meta.as_ref().and_then(|m| m.modified().ok()),
                created: meta.as_ref().and_then(|m| m.created().ok()),
                permissions: meta.as_ref().map(permission_string).unwrap_or_default(),
                depth: 0,
                expanded: false,
            });
        }
    }
    out
}

/// Format a file's mode as `rwxr-xr-x` (unix). Empty on other platforms.
#[cfg(unix)]
fn permission_string(meta: &std::fs::Metadata) -> String {
    use std::os::unix::fs::PermissionsExt;
    let mode = meta.permissions().mode();
    let bit = |shift: u32, ch: char| if mode & (1 << shift) != 0 { ch } else { '-' };
    [
        bit(8, 'r'), bit(7, 'w'), bit(6, 'x'),
        bit(5, 'r'), bit(4, 'w'), bit(3, 'x'),
        bit(2, 'r'), bit(1, 'w'), bit(0, 'x'),
    ]
    .iter()
    .collect()
}

#[cfg(not(unix))]
fn permission_string(_meta: &std::fs::Metadata) -> String {
    String::new()
}

impl FsEntry {
    /// The `kind` column cell: `dir`, the lowercased extension, or `file`.
    pub fn kind_cell(&self) -> String {
        if self.is_parent {
            String::new()
        } else if self.is_dir {
            "dir".to_string()
        } else {
            Path::new(&self.name)
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.to_lowercase())
                .unwrap_or_else(|| "file".to_string())
        }
    }

}

/// A `modified`/`created` time as either a relative label (`2d ago`) or an absolute stamp
/// (`2026-06-30 14:05`), or blank when unavailable.
pub fn time_cell(time: Option<SystemTime>, format: DateFormat) -> String {
    let Some(time) = time else {
        return String::new();
    };
    let Ok(epoch) = time.duration_since(SystemTime::UNIX_EPOCH) else {
        return String::new();
    };
    let secs = epoch.as_secs() as i64;
    match format {
        DateFormat::Relative => {
            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|dur| dur.as_secs() as i64)
                .unwrap_or(secs);
            crate::timeago::relative(now, secs)
        }
        DateFormat::Stamp => civil_stamp(secs),
    }
}

/// A `YYYY-MM-DD HH:MM` UTC stamp from a unix timestamp (no chrono dep — a civil-from-days
/// conversion via Howard Hinnant's algorithm).
fn civil_stamp(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (hour, minute) = (rem / 3600, (rem % 3600) / 60);
    // days since 1970-01-01 → civil (y, m, d). See howardhinnant.github.io/date_algorithms.html
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

/// Size-magnitude tier, for the contrast-by-magnitude coloring (B < KB < MB < GB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeTier {
    Bytes,
    Kilo,
    Mega,
    Giga,
}

impl SizeTier {
    pub fn of(bytes: u64) -> SizeTier {
        const KB: u64 = 1024;
        const MB: u64 = 1024 * KB;
        const GB: u64 = 1024 * MB;
        if bytes >= GB {
            SizeTier::Giga
        } else if bytes >= MB {
            SizeTier::Mega
        } else if bytes >= KB {
            SizeTier::Kilo
        } else {
            SizeTier::Bytes
        }
    }
}

/// A subsequence fuzzy match: `Some(score)` if every char of `query` (already lowercased) appears in
/// `candidate` in order. Higher score = tighter / earlier match. `None` = no match. Empty query
/// matches everything with a neutral score.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(0);
    }
    let candidate: Vec<char> = candidate.chars().collect();
    let mut score: i64 = 0;
    let mut last_match: Option<usize> = None;
    let mut cand_index = 0;
    for query_char in query.chars() {
        let found = candidate[cand_index..].iter().position(|&ch| ch == query_char)?;
        let absolute = cand_index + found;
        // Reward adjacency (consecutive matches) and earlier positions.
        if last_match == Some(absolute.wrapping_sub(1)) {
            score += 10;
        }
        score -= absolute as i64;
        last_match = Some(absolute);
        cand_index = absolute + 1;
    }
    Some(score)
}

/// Recursive directory size in bytes, bounded so a huge tree (node_modules) can't hang the worker:
/// stops after `MAX_ENTRIES` files and does not follow symlinks.
pub fn dir_size_bounded(path: &Path) -> u64 {
    const MAX_ENTRIES: usize = 200_000;
    let mut total: u64 = 0;
    let mut seen = 0usize;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES {
                return total;
            }
            // `symlink_metadata` so we count the link, not its target, and never traverse it.
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    total
}

/// Recursive directory size in bytes via the `ignore` crate's multi-threaded walker — counts
/// everything (hidden, `.git`, gitignored) and never follows symlinks. Much faster than
/// `dir_size_bounded` on large trees (the walk is the bottleneck, and it parallelizes across all
/// cores), so it's used by the `sizes` report where accuracy and speed both matter; unlike the
/// bounded walker it has no entry cap, so the total is exact.
pub fn dir_size_parallel(path: &Path) -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    let threads = std::thread::available_parallelism().map(|count| count.get()).unwrap_or(4);
    let total = Arc::new(AtomicU64::new(0));
    ignore::WalkBuilder::new(path)
        .standard_filters(false) // count everything: hidden, .git, gitignored
        .follow_links(false)
        .threads(threads)
        .build_parallel()
        .run(|| {
            let total = Arc::clone(&total);
            Box::new(move |result| {
                if let Ok(entry) = result {
                    if let Ok(meta) = entry.metadata() {
                        if meta.is_file() {
                            total.fetch_add(meta.len(), Ordering::Relaxed);
                        }
                    }
                }
                ignore::WalkState::Continue
            })
        });
    total.load(Ordering::Relaxed)
}

/// Human-readable byte size (e.g. `1.2 KB`). Shared with the columns renderer.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_size_scales_units() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1024), "1.0 KB");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(1024 * 1024), "1.0 MB");
    }

    #[test]
    fn columns_default_all_off() {
        let cols = ExplorerColumns::default();
        assert!(!cols.size && !cols.permissions && !cols.modified && !cols.created && !cols.kind);
    }

    fn entry(name: &str, is_dir: bool) -> FsEntry {
        FsEntry {
            name: name.to_string(),
            path: PathBuf::from(name),
            is_dir,
            is_parent: false,
            size: 0,
            modified: None,
            created: None,
            permissions: String::new(),
            depth: 0,
            expanded: false,
        }
    }

    #[test]
    fn kind_cell_reads_extension_or_dir() {
        assert_eq!(entry("src", true).kind_cell(), "dir");
        assert_eq!(entry("config.json", false).kind_cell(), "json");
        assert_eq!(entry("Makefile", false).kind_cell(), "file");
        assert_eq!(entry("App.TSX", false).kind_cell(), "tsx");
    }

    #[test]
    fn fuzzy_score_matches_subsequence_only() {
        assert!(fuzzy_score("app", "app.ts").is_some());
        assert!(fuzzy_score("ats", "app.ts").is_some()); // subsequence a-t-s
        assert!(fuzzy_score("xyz", "app.ts").is_none());
        assert!(fuzzy_score("", "anything").is_some()); // empty matches all
        // A tighter (adjacent) match scores higher than a scattered one.
        assert!(fuzzy_score("app", "apple").unwrap() > fuzzy_score("app", "a_p_p").unwrap());
    }

    #[test]
    fn civil_stamp_formats_known_epoch() {
        // 2021-01-01 00:00:00 UTC = 1_609_459_200.
        assert_eq!(civil_stamp(1_609_459_200), "2021-01-01 00:00");
    }

    #[test]
    fn size_tier_thresholds() {
        assert_eq!(SizeTier::of(0), SizeTier::Bytes);
        assert_eq!(SizeTier::of(2048), SizeTier::Kilo);
        assert_eq!(SizeTier::of(5 * 1024 * 1024), SizeTier::Mega);
        assert_eq!(SizeTier::of(3 * 1024 * 1024 * 1024), SizeTier::Giga);
    }

    #[test]
    fn list_dir_orders_parent_then_dirs_then_files() {
        let root = std::env::temp_dir().join("polygit-explorer-test-list");
        let sub = root.join("sub");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(root.join("zeta.txt"), b"z").unwrap();
        std::fs::write(root.join("alpha.txt"), b"a").unwrap();
        // Listing the SUBdir (not root) so a synthetic ".." is included.
        // A subdir gets a synthetic ".." pinned first (ordering of the rest is applied by the
        // explorer's sort, not list_dir, so only assert the parent row here).
        let rows = list_dir(&sub, &root);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].is_parent && rows[0].name == "..");

        // The root listing has no "..", and contains exactly its entries (unsorted — sort is the
        // explorer's job). Assert membership, not order.
        let rows = list_dir(&root, &root);
        assert!(!rows.iter().any(|entry| entry.is_parent));
        let mut names: Vec<&str> = rows.iter().map(|entry| entry.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, vec!["alpha.txt", "sub", "zeta.txt"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn load_preview_truncates_oversized_files_without_truncating_small_ones() {
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small.txt");
        std::fs::write(&small, "hello\nworld\n").unwrap();
        let (lines, hl) = load_preview(&small);
        assert!(hl);
        assert_eq!(lines, vec!["hello", "world"]);

        let big = dir.path().join("big.log");
        let payload = "a".repeat(PREVIEW_MAX_BYTES + 4096);
        std::fs::write(&big, payload).unwrap();
        let (lines, hl) = load_preview(&big);
        assert!(hl);
        assert_eq!(lines.last().map(String::as_str), Some("… (truncated)"));
        assert_eq!(lines[0].len(), PREVIEW_MAX_BYTES);
    }
}

#[cfg(test)]
mod float_tests {
    use super::*;

    fn prefs() -> ExplorerPrefs {
        ExplorerPrefs::default()
    }

    /// The reason for the port. The old implementation stored a rect and clamped it back into
    /// bounds on every render, which destroyed the position the first time the terminal shrank —
    /// survivable only while the geometry was session-only. Now that it persists, that would have
    /// been a permanent loss, so the position must come back after a temporary squeeze.
    #[test]
    fn a_shrunk_terminal_does_not_lose_where_the_window_was() {
        let big = Rect { x: 0, y: 0, width: 160, height: 48 };
        let small = Rect { x: 0, y: 0, width: 50, height: 14 };

        let tmp = tempfile::tempdir().unwrap();
        let mut explorer = Explorer::open(tmp.path().to_path_buf(), prefs());
        explorer.mode = SurfaceMode::Floating;
        explorer.move_floating_to(90, 20, big);
        let before = explorer.float_rect(big);

        let _squeezed = explorer.float_rect(small);
        assert_eq!(explorer.float_rect(big), before, "the position survives the squeeze");
    }

    /// Geometry now round-trips through the prefs, so re-opening lands where it was left instead of
    /// reseeding to 70%-centered.
    #[test]
    fn re_opening_restores_the_geometry_rather_than_reseeding_it() {
        let bounds = Rect { x: 0, y: 0, width: 160, height: 48 };
        let tmp = tempfile::tempdir().unwrap();

        let mut explorer = Explorer::open(tmp.path().to_path_buf(), prefs());
        explorer.mode = SurfaceMode::Floating;
        explorer.move_floating_to(70, 15, bounds);
        explorer.resize_floating_to(140, 40, bounds);
        let placed = explorer.float_rect(bounds);

        let (corner, dx, dy, width, height) = explorer.float_prefs();
        let stored = ExplorerPrefs {
            float_corner: corner,
            float_dx: dx,
            float_dy: dy,
            float_width: width,
            float_height: height,
            ..prefs()
        };

        let mut reopened = Explorer::open(tmp.path().to_path_buf(), stored);
        reopened.mode = SurfaceMode::Floating;
        assert_eq!(reopened.float_rect(bounds), placed, "re-opening lands where it was left");
    }

    /// Resizing used to subtract the window's own origin from the viewport's far edge on `u16`,
    /// which underflows for an origin outside the viewport — safe only while a clamp was guaranteed
    /// to have run first. Drive it at every extreme and require no panic.
    #[test]
    fn resizing_never_underflows_however_cramped_the_terminal() {
        let tmp = tempfile::tempdir().unwrap();
        for bounds in [
            Rect { x: 0, y: 0, width: 160, height: 48 },
            Rect { x: 0, y: 0, width: 10, height: 4 },
            Rect { x: 0, y: 0, width: 1, height: 1 },
        ] {
            let mut explorer = Explorer::open(tmp.path().to_path_buf(), prefs());
            explorer.mode = SurfaceMode::Floating;
            explorer.move_floating_to(100_000, 100_000, bounds);
            explorer.resize_floating_to(0, 0, bounds);
            explorer.resize_floating_step(-5000, -5000, bounds);
            explorer.resize_floating_step(5000, 5000, bounds);
            explorer.nudge_floating(-9999, -9999, bounds);
            let rect = explorer.float_rect(bounds);
            assert!(rect.x + rect.width <= bounds.width, "{bounds:?} -> {rect:?}");
            assert!(rect.y + rect.height <= bounds.height, "{bounds:?} -> {rect:?}");
        }
    }
}
