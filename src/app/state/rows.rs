//! Visible-row emission: filter/sort, grouped and tree row lists, header collapse.

use super::*;

/// A repo's frozen filter/sort fields, snapshotted under a single lock in `visible_indices`
/// before sorting — see that function for why re-locking live inside the comparator is unsafe.
struct RankedRepo {
    index: usize,
    /// Fuzzy-match score against a name filter; 0 when no name filter is active.
    score: i32,
    name_lower: String,
    sort_key: RepoSortKey,
}

/// A frozen per-repo sort key for the currently-active `SortColumn`, captured once per repo
/// instead of read live on every pairwise comparison during a sort. Only same-variant keys are
/// ever compared in practice since `sort_column` is fixed for the whole `visible_indices` call,
/// but the derived `Ord` (which orders by variant position first) is a valid total order
/// regardless of that.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum RepoSortKey {
    Text(String),
    Num(u32),
    NumPair(u32, u32),
    Timestamp(i64),
    PullRequest(bool, u32),
    Bool(bool),
}

impl AppState {
    pub fn visible_indices(&self) -> Vec<usize> {
        if let Some(cache) = self.frame_cache.as_ref() {
            return cache.visible_indices.clone();
        }
        let worktree_counts = if self.sort_column == SortColumn::Worktrees {
            Some(self.build_worktree_counts())
        } else {
            None
        };
        let filter = self.filter.as_ref().map(|filter| filter.to_lowercase());
        // A non-`@` name filter ranks results by fuzzy relevance (best first) like fzf; the `@`
        // status filter and the no-filter case keep the active column sort.
        let name_needle = filter
            .as_deref()
            .filter(|needle| !needle.is_empty() && !needle.starts_with('@'));
        // Snapshot each candidate repo's filter/sort fields under ONE lock, before sorting. The
        // comparators here used to re-lock `self.repos[x]` live on every comparison — since each
        // repo's mutex is independent of AppState's own lock, a background pull/detail worker
        // mutating `RepoState` (status, dirty_count, ahead/behind, …) between two comparisons of
        // the SAME pair could flip the result mid-sort, violating the total-order guarantee
        // `sort_by` requires and panicking ("user-provided comparison function does not correctly
        // implement a total order"). Locking once up front freezes every comparison against a
        // consistent snapshot instead of live, concurrently-mutating state.
        let mut scored: Vec<RankedRepo> = self
            .repos
            .iter()
            .enumerate()
            .filter_map(|(index, repo)| {
                let state = repo.lock().unwrap();
                self.rank_repo(index, &state, filter.as_deref(), worktree_counts.as_ref())
            })
            .collect();
        self.sort_ranked(&mut scored, name_needle.is_some());
        scored.into_iter().map(|ranked| ranked.index).collect()
    }

    pub(crate) fn build_worktree_counts(&self) -> HashMap<String, u32> {
        let mut counts: HashMap<String, u32> = HashMap::new();
        for worktree in &self.worktrees {
            *counts.entry(worktree.repo.clone()).or_insert(0) += 1;
        }
        counts
    }

    fn rank_repo(
        &self,
        index: usize,
        state: &RepoState,
        filter: Option<&str>,
        worktree_counts: Option<&HashMap<String, u32>>,
    ) -> Option<RankedRepo> {
        if state.hidden || !self.status_filter.matches(&state.status) {
            return None;
        }
        // The Favorites status-filter is repo-level (favorite_key by absolute path).
        if self.status_filter == StatusFilter::Favorites
            && !self.favorites.contains(&state.favorite_key)
        {
            return None;
        }
        // Branch-existence filter (`Ctrl+F`): a repo passes only once its bulk branch data
        // has arrived AND matches — `None` (not yet fetched) is "not yet known to match",
        // not "matches", so results only grow in as the background scan completes.
        if let Some(name) = self.branch_filter.as_deref()
            && !state
                .branches
                .as_ref()
                .is_some_and(|branches| self.branch_filter_mode.matches(branches, name))
        {
            return None;
        }
        let score = match filter {
            None => Some(0),
            Some(needle) => match needle.strip_prefix('@') {
                Some(token) => Self::status_token_matches(state, token).then_some(0),
                None => crate::fuzzy::fuzzy_match(&state.rel_path, needle).map(|(score, _)| score),
            },
        }?;
        Some(RankedRepo {
            index,
            score,
            name_lower: state.rel_path.to_lowercase(),
            sort_key: self.repo_sort_key(state, worktree_counts),
        })
    }

    fn sort_ranked(&self, scored: &mut [RankedRepo], use_fuzzy: bool) {
        if use_fuzzy {
            // Rank by fuzzy score (best first), tie-break by name ascending.
            scored.sort_by(|left, right| {
                right.score.cmp(&left.score).then_with(|| left.name_lower.cmp(&right.name_lower))
            });
        } else {
            // The list is sorted by the active column (direction-aware), then ties break by name
            // (rel_path) ascending — always alphabetical, never discovery order, and independent of
            // the primary direction (so `branch ▼` lists branches Z→A but each branch's repos A→Z).
            scored.sort_by(|left, right| {
                let primary = match self.sort_dir {
                    SortDir::Asc => left.sort_key.cmp(&right.sort_key),
                    SortDir::Desc => left.sort_key.cmp(&right.sort_key).reverse(),
                };
                primary.then_with(|| left.name_lower.cmp(&right.name_lower))
            });
        }
    }

    /// Build the single-pass per-frame snapshot (`FrameCache`), locking each repo at most once.
    pub fn build_frame_cache(&self) -> FrameCache {
        let worktree_counts = self.build_worktree_counts();
        let filter = self.filter.as_ref().map(|filter| filter.to_lowercase());
        let name_needle = filter
            .as_deref()
            .filter(|needle| !needle.is_empty() && !needle.starts_with('@'));

        let mut queued = 0usize;
        let mut running = 0usize;
        let mut updated = 0usize;
        let mut up_to_date = 0usize;
        let mut skipped = 0usize;
        let mut failed = 0usize;
        let mut no_upstream = 0usize;
        let mut throttled = 0usize;
        let mut max_name_len = 10usize;
        let mut any_retryable = false;
        let mut any_refetchable = false;
        let mut has_worktrees = !self.worktrees_done;
        let mut has_branches = !self.discovery_done;
        let mut has_stashes = !self.discovery_done;
        let mut fav_flags = vec![false; self.repos.len()];
        let mut retry_flags = vec![false; self.repos.len()];
        let mut refetch_flags = vec![false; self.repos.len()];
        let mut scored: Vec<RankedRepo> = Vec::with_capacity(self.repos.len());

        for (index, repo) in self.repos.iter().enumerate() {
            let state = repo.lock().unwrap();
            max_name_len = max_name_len.max(state.rel_path.len());
            let is_retryable = state.status.is_retryable();
            let is_refetchable = !state.status.is_running();
            retry_flags[index] = is_retryable;
            refetch_flags[index] = is_refetchable;
            any_retryable |= is_retryable;
            any_refetchable |= is_refetchable;
            if self.favorites_first && self.favorites.contains(&state.favorite_key) {
                fav_flags[index] = true;
            }
            if !has_worktrees && worktree_counts.contains_key(&state.name) {
                has_worktrees = true;
            }
            if !has_branches {
                has_branches = match state.details.as_ref() {
                    None => true,
                    Some(details) => details.branch_count > 1,
                };
            }
            if !has_stashes {
                has_stashes = match state.details.as_ref() {
                    None => true,
                    Some(details) => details.stash_count > 0,
                };
            }
            if !state.hidden {
                match &state.status {
                    RepoStatus::Queued => queued += 1,
                    RepoStatus::Running { .. } => running += 1,
                    RepoStatus::Updated => updated += 1,
                    RepoStatus::UpToDate => up_to_date += 1,
                    RepoStatus::NoUpstream => no_upstream += 1,
                    RepoStatus::Skipped => skipped += 1,
                    RepoStatus::Throttled => throttled += 1,
                    RepoStatus::Failed => failed += 1,
                }
            }
            if let Some(ranked) =
                self.rank_repo(index, &state, filter.as_deref(), Some(&worktree_counts))
            {
                scored.push(ranked);
            }
        }

        self.sort_ranked(&mut scored, name_needle.is_some());
        let visible_indices: Vec<usize> = scored.into_iter().map(|ranked| ranked.index).collect();
        let visible_rows = self.rows_from_visible(&visible_indices, Some(&fav_flags));
        let selected_row = visible_rows.get(self.selected).copied();
        let selected_repo_index = match selected_row {
            Some(ListRow::Repo { repo_idx, .. }) => Some(repo_idx),
            _ => None,
        };
        let selected_repo_retryable = selected_repo_index.is_some_and(|idx| retry_flags[idx]);
        let selected_repo_refetchable = selected_repo_index.is_some_and(|idx| refetch_flags[idx]);
        let effective_columns = ColumnFlags {
            status: self.columns.status,
            ahead_behind: self.columns.ahead_behind,
            dirty: self.columns.dirty,
            last_commit: self.columns.last_commit,
            worktrees: self.columns.worktrees && has_worktrees,
            branches: self.columns.branches && has_branches,
            stashes: self.columns.stashes && has_stashes,
            pulled_commits: self.columns.pulled_commits && self.pulled_seen,
            pulled_files: self.columns.pulled_files && self.pulled_seen,
            pull_request: self.columns.pull_request,
            favorite: self.columns.favorite,
        };

        FrameCache {
            counts: (queued, running, updated, up_to_date, skipped, failed, no_upstream, throttled),
            max_name_len,
            effective_columns,
            worktree_counts,
            any_retryable,
            any_refetchable,
            visible_indices,
            visible_rows,
            selected_row,
            selected_repo_index,
            selected_repo_retryable,
            selected_repo_refetchable,
        }
    }

    pub fn begin_frame_cache(&mut self) {
        self.frame_cache = Some(self.build_frame_cache());
    }

    pub fn end_frame_cache(&mut self) {
        self.frame_cache = None;
    }

    /// Borrow the cached visible rows during a render frame (zero allocation), or compute live
    /// outside of rendering.
    pub fn cached_visible_rows(&self) -> std::borrow::Cow<'_, [ListRow]> {
        match self.frame_cache.as_ref() {
            Some(cache) => std::borrow::Cow::Borrowed(&cache.visible_rows),
            None => std::borrow::Cow::Owned(self.visible_rows()),
        }
    }

    /// Every branch name across ALL discovered repos (not just `visible_indices()`) that `mode`
    /// would accept, with how many repos have it — a standalone lookup spanning the whole scan
    /// regardless of the status/name filter, since "what branches exist here" isn't scoped by
    /// what's currently shown. Only `hidden` repos are skipped. Sorted by count desc, then name
    /// asc.
    pub fn branch_aggregate(&self, mode: BranchExistenceMode) -> Vec<(String, usize)> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for repo in &self.repos {
            let state = repo.lock().unwrap();
            if state.hidden {
                continue;
            }
            let Some(branches) = state.branches.as_ref() else {
                continue;
            };
            let names: Box<dyn Iterator<Item = &String>> = match mode {
                BranchExistenceMode::Active => Box::new(branches.active.iter()),
                BranchExistenceMode::Local => Box::new(branches.local.iter()),
                BranchExistenceMode::Remote => Box::new(branches.remote.iter()),
                BranchExistenceMode::Any => Box::new(branches.local.iter().chain(branches.remote.iter())),
            };
            let mut seen_this_repo: HashSet<&str> = HashSet::new();
            for name in names {
                if seen_this_repo.insert(name.as_str()) {
                    *counts.entry(name.clone()).or_insert(0) += 1;
                }
            }
        }
        let mut pairs: Vec<(String, usize)> = counts.into_iter().collect();
        pairs.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
        pairs
    }

    /// `branch_aggregate` for the open branch-filter modal's mode, further narrowed by its live
    /// query (case-insensitive substring — matching `BranchPicker::filtered()`'s convention).
    pub fn branch_filter_modal_rows(&self) -> Vec<(String, usize)> {
        let Some(modal) = self.branch_filter_modal.as_ref() else {
            return Vec::new();
        };
        let needle = modal.query.to_lowercase();
        self.branch_aggregate(modal.mode)
            .into_iter()
            .filter(|(name, _)| needle.is_empty() || name.to_lowercase().contains(&needle))
            .collect()
    }

    fn repo_sort_key(
        &self,
        state: &RepoState,
        worktree_counts: Option<&HashMap<String, u32>>,
    ) -> RepoSortKey {
        match self.sort_column {
            SortColumn::Name => RepoSortKey::Text(state.rel_path.to_lowercase()),
            SortColumn::Branch => {
                RepoSortKey::Text(state.branch.as_deref().unwrap_or("").to_lowercase())
            }
            SortColumn::Status => RepoSortKey::Num(state.status.sort_rank() as u32),
            SortColumn::AheadBehind => {
                let details = state.details.as_ref();
                RepoSortKey::NumPair(
                    details.and_then(|d| d.behind).unwrap_or(0),
                    details.and_then(|d| d.ahead).unwrap_or(0),
                )
            }
            SortColumn::Dirty => {
                RepoSortKey::Num(state.details.as_ref().map_or(0, |d| d.dirty_count))
            }
            SortColumn::LastCommit => {
                // Newest first under ascending feels wrong; use the raw timestamp ascending
                // (oldest first), so Desc gives newest first.
                RepoSortKey::Timestamp(state.details.as_ref().map_or(0, |d| d.commit_timestamp))
            }
            SortColumn::Worktrees => {
                let count = match worktree_counts {
                    Some(counts) => counts.get(&state.name).copied().unwrap_or(0),
                    None => self.worktrees.iter().filter(|worktree| worktree.repo == state.name).count() as u32,
                };
                RepoSortKey::Num(count)
            }
            SortColumn::Branches => {
                RepoSortKey::Num(state.details.as_ref().map_or(0, |d| d.branch_count))
            }
            SortColumn::Stashes => {
                RepoSortKey::Num(state.details.as_ref().map_or(0, |d| d.stash_count))
            }
            SortColumn::PulledCommits => {
                RepoSortKey::Num(state.pull_result.as_ref().map_or(0, |p| p.commits))
            }
            SortColumn::PulledFiles => {
                RepoSortKey::Num(state.pull_result.as_ref().map_or(0, |p| p.files))
            }
            SortColumn::PullRequest => {
                // Repos with a shown PR first (by number asc), PR-less repos last (in Asc). A
                // merged/closed PR counts as PR-less unless the "Merged PRs" setting is on.
                let number = state
                    .pr
                    .as_ref()
                    .filter(|pr| pr.shown(self.show_merged_prs))
                    .map(|pr| pr.number);
                RepoSortKey::PullRequest(number.is_none(), number.unwrap_or(0))
            }
            SortColumn::Favorite => {
                // Favorited repos first (Asc) — keyed by absolute path, like `is_favorite`.
                RepoSortKey::Bool(!self.favorites.contains(&state.favorite_key))
            }
        }
    }

    pub fn visible_rows(&self) -> Vec<ListRow> {
        if let Some(cache) = self.frame_cache.as_ref() {
            return cache.visible_rows.clone();
        }
        let visible = self.visible_indices();
        self.rows_from_visible(&visible, None)
    }

    fn rows_from_visible(&self, visible: &[usize], fav_flags: Option<&[bool]>) -> Vec<ListRow> {
        // Favorites-first: pin a "★ Favorites" section at the top (favorited repos in sort order),
        // then render the rest of the views below with favorites excluded from their normal place.
        let is_fav = |idx: usize| match fav_flags {
            Some(flags) => flags.get(idx).copied().unwrap_or(false),
            None => self.is_favorite(idx),
        };
        let favorites: Vec<usize> = if self.favorites_first {
            visible.iter().copied().filter(|&idx| is_fav(idx)).collect()
        } else {
            Vec::new()
        };
        let mut rows = Vec::new();
        let body_visible: Vec<usize> = if favorites.is_empty() {
            visible.to_vec()
        } else {
            rows.push(ListRow::FavoritesHeader);
            rows.extend(favorites.iter().map(|&repo_idx| ListRow::Repo { repo_idx, depth: 0 }));
            rows.push(ListRow::Spacer);
            visible.iter().copied().filter(|&idx| !is_fav(idx)).collect()
        };
        // Tree view wins when active; groups subdivide repos inside each folder (tree+groups).
        let body = if self.tree_active() {
            self.visible_rows_tree(&body_visible)
        } else if !self.grouping_active() {
            body_visible.into_iter().map(ListRow::repo).collect()
        } else {
            self.grouped_rows(&body_visible, None, 0)
        };
        rows.extend(body);
        rows
    }

    fn grouped_rows(&self, visible: &[usize], parent: Option<usize>, base_depth: u16) -> Vec<ListRow> {
        let group_count = self.groups.len();
        // Collapse eligibility uses the TOTAL assigned membership (stable under filters).
        let mut totals = vec![0usize; group_count + 1];
        for assignment in &self.repo_group_map {
            totals[assignment.unwrap_or(group_count)] += 1;
        }
        let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); group_count + 1];
        for &repo_idx in visible {
            let bucket = self
                .repo_group_map
                .get(repo_idx)
                .copied()
                .flatten()
                .unwrap_or(group_count);
            buckets[bucket].push(repo_idx);
        }
        let repo_depth = base_depth;
        // Nothing matched any named group → plain flat list (no lone "ungrouped" header).
        if buckets[..group_count].iter().all(|bucket| bucket.is_empty()) {
            return buckets
                .swap_remove(group_count)
                .into_iter()
                .map(|repo_idx| ListRow::Repo { repo_idx, depth: repo_depth })
                .collect();
        }
        let mut rows = Vec::new();
        for (group_idx, bucket) in buckets.iter().enumerate() {
            if bucket.is_empty() {
                continue;
            }
            // Spacers separate top-level sections only (tree folders separate by indentation).
            if parent.is_none() && !rows.is_empty() {
                rows.push(ListRow::Spacer);
            }
            let collapsible = totals[group_idx] > self.collapse_threshold;
            rows.push(ListRow::GroupHeader { group_idx, parent, collapsible, depth: base_depth });
            let collapsed = collapsible
                && self.collapsed_groups.contains(&self.group_collapse_key(group_idx, parent));
            if !collapsed {
                // Repos sit at the same depth as their group header — the header is a divider,
                // not an extra indent level (matching the original flat-under-header look).
                rows.extend(
                    bucket
                        .iter()
                        .map(|&repo_idx| ListRow::Repo { repo_idx, depth: repo_depth }),
                );
            }
        }
        rows
    }

    fn visible_rows_tree(&self, visible: &[usize]) -> Vec<ListRow> {
        use std::collections::HashMap;
        let pos: HashMap<usize, usize> =
            visible.iter().enumerate().map(|(order, &idx)| (idx, order)).collect();

        // Mark every node whose subtree contains a visible repo (walk up from each visible repo).
        let mut owner: HashMap<usize, usize> = HashMap::new();
        for (node_idx, node) in self.tree_nodes.iter().enumerate() {
            for &repo_idx in &node.repos {
                owner.insert(repo_idx, node_idx);
            }
        }
        let mut has_visible = vec![false; self.tree_nodes.len()];
        for &repo_idx in visible {
            let mut current = owner.get(&repo_idx).copied();
            while let Some(node_idx) = current {
                if has_visible[node_idx] {
                    break;
                }
                has_visible[node_idx] = true;
                current = self.tree_nodes[node_idx].parent;
            }
        }

        let mut rows = Vec::new();
        // Root-level repos: those not assigned to any folder node (the tree's implicit root), in
        // sort order — and grouped when grouping's on. Uses the node ownership map rather than the
        // raw rel_path so the multi-root forest (paths prefixed with a root label) partitions right.
        let root_repos: Vec<usize> =
            visible.iter().copied().filter(|idx| !owner.contains_key(idx)).collect();
        if !root_repos.is_empty() {
            if self.grouping_active() {
                rows.extend(self.grouped_rows(&root_repos, None, 0));
            } else {
                rows.extend(root_repos.into_iter().map(ListRow::repo));
            }
        }

        // Top-level folders, sorted by name, each walked in pre-order.
        let mut top: Vec<usize> = (0..self.tree_nodes.len())
            .filter(|&idx| self.tree_nodes[idx].parent.is_none())
            .collect();
        top.sort_by(|&a, &b| self.tree_nodes[a].name.cmp(&self.tree_nodes[b].name));
        for node_idx in top {
            self.emit_tree_node(node_idx, &pos, &has_visible, &mut rows);
        }
        rows
    }

    fn emit_tree_node(
        &self,
        node_idx: usize,
        pos: &std::collections::HashMap<usize, usize>,
        has_visible: &[bool],
        rows: &mut Vec<ListRow>,
    ) {
        if !has_visible.get(node_idx).copied().unwrap_or(false) {
            return;
        }
        let node = &self.tree_nodes[node_idx];
        rows.push(ListRow::FolderHeader { node_idx, depth: node.depth });
        if self.collapsed_folders.contains(&node.rel_path) {
            return;
        }
        for &child in &node.children {
            self.emit_tree_node(child, pos, has_visible, rows);
        }
        // This folder's own repos, in global sort order.
        let mut own: Vec<usize> = node.repos.iter().copied().filter(|idx| pos.contains_key(idx)).collect();
        own.sort_by_key(|idx| pos[idx]);
        if own.is_empty() {
            return;
        }
        if self.grouping_active() {
            rows.extend(self.grouped_rows(&own, Some(node_idx), node.depth + 1));
        } else {
            let depth = node.depth + 1;
            rows.extend(own.into_iter().map(|repo_idx| ListRow::Repo { repo_idx, depth }));
        }
    }

    pub fn group_collapse_key(&self, group_idx: usize, parent: Option<usize>) -> String {
        let name = self.group_name(group_idx);
        match parent.and_then(|node_idx| self.tree_nodes.get(node_idx)) {
            Some(node) => format!("{}::{name}", node.rel_path),
            None => name.to_string(),
        }
    }

    pub fn group_visible_members(&self, group_idx: usize) -> Vec<usize> {
        let sentinel = self.groups.len();
        self.visible_indices()
            .into_iter()
            .filter(|&repo_idx| {
                self.repo_group_map
                    .get(repo_idx)
                    .copied()
                    .flatten()
                    .unwrap_or(sentinel)
                    == group_idx
            })
            .collect()
    }

    pub fn selected_row(&self) -> Option<ListRow> {
        if let Some(cache) = self.frame_cache.as_ref() {
            return cache.selected_row;
        }
        self.visible_rows().get(self.selected).copied()
    }

    pub(crate) fn row_selectable_in(rows: &[ListRow], total: usize, idx: usize) -> bool {
        match rows.get(idx) {
            Some(ListRow::Repo { .. }) => true,
            Some(ListRow::FolderHeader { .. }) => true,
            Some(ListRow::GroupHeader { collapsible, .. }) => *collapsible,
            Some(ListRow::FavoritesHeader) | Some(ListRow::Spacer) => false,
            None => idx < total,
        }
    }

    pub(super) fn is_selectable_header(row: ListRow) -> bool {
        matches!(
            row,
            ListRow::FolderHeader { .. } | ListRow::GroupHeader { collapsible: true, .. }
        )
    }

    pub(super) fn header_collapsed(&self, row: ListRow) -> bool {
        match row {
            ListRow::FolderHeader { node_idx, .. } => self
                .tree_nodes
                .get(node_idx)
                .is_some_and(|node| self.collapsed_folders.contains(&node.rel_path)),
            ListRow::GroupHeader { group_idx, parent, collapsible: true, .. } => {
                self.collapsed_groups.contains(&self.group_collapse_key(group_idx, parent))
            }
            _ => false,
        }
    }

    pub(super) fn set_header_collapsed(&mut self, row: ListRow, collapsed: bool) {
        match row {
            ListRow::FolderHeader { node_idx, .. } => {
                if let Some(node) = self.tree_nodes.get(node_idx) {
                    let key = node.rel_path.clone();
                    if collapsed {
                        self.collapsed_folders.insert(key);
                    } else {
                        self.collapsed_folders.remove(&key);
                    }
                }
            }
            ListRow::GroupHeader { group_idx, parent, collapsible: true, .. } => {
                let key = self.group_collapse_key(group_idx, parent);
                if collapsed {
                    self.collapsed_groups.insert(key);
                } else {
                    self.collapsed_groups.remove(&key);
                }
            }
            _ => {}
        }
    }

    pub fn toggle_selected_header(&mut self) -> bool {
        let Some(row) = self.selected_row() else {
            return false;
        };
        if Self::is_selectable_header(row) {
            let collapsed = self.header_collapsed(row);
            self.set_header_collapsed(row, !collapsed);
            let total = self.list_len();
            self.selected = self.selected.min(total.saturating_sub(1));
            self.snap_selection(false);
            true
        } else {
            false
        }
    }

    pub(crate) fn snap_selection(&mut self, prefer_down: bool) {
        let rows = self.visible_rows();
        let total = rows.len() + 1 + usize::from(self.has_errors());
        self.selected = self.selected.min(total.saturating_sub(1));
        if Self::row_selectable_in(&rows, total, self.selected) {
            return;
        }
        let down = (self.selected + 1..total).find(|&idx| Self::row_selectable_in(&rows, total, idx));
        let up = (0..self.selected)
            .rev()
            .find(|&idx| Self::row_selectable_in(&rows, total, idx));
        let (first, second) = if prefer_down { (down, up) } else { (up, down) };
        if let Some(idx) = first.or(second) {
            self.selected = idx;
        }
    }

    pub fn toggle_group_collapsed(&mut self, group_idx: usize, parent: Option<usize>) {
        let key = self.group_collapse_key(group_idx, parent);
        if !self.collapsed_groups.remove(&key) {
            self.collapsed_groups.insert(key);
        }
        let total = self.list_len();
        self.selected = self.selected.min(total.saturating_sub(1));
        self.snap_selection(false);
        // Persisted on exit (like sort), not on every toggle.
    }

    fn clamp_and_snap(&mut self) {
        let total = self.list_len();
        self.selected = self.selected.min(total.saturating_sub(1));
        self.snap_selection(false);
    }

    fn tree_descendant_nodes(&self, node_idx: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut stack = vec![node_idx];
        while let Some(idx) = stack.pop() {
            out.push(idx);
            if let Some(node) = self.tree_nodes.get(idx) {
                stack.extend(node.children.iter().copied());
            }
        }
        out
    }

    pub fn collapse_all(&mut self) {
        for row in self.visible_rows() {
            if Self::is_selectable_header(row) {
                self.set_header_collapsed(row, true);
            }
        }
        self.result_overlay = false;
        self.clamp_and_snap();
    }

    pub fn expand_all(&mut self) {
        self.collapsed_folders.clear();
        self.collapsed_groups.clear();
        self.result_overlay = false;
        self.clamp_and_snap();
    }

    pub fn expand_subtree(&mut self) {
        use std::collections::HashSet;
        match self.selected_row() {
            Some(ListRow::FolderHeader { node_idx, .. }) => {
                let nodes = self.tree_descendant_nodes(node_idx);
                let folders: HashSet<String> = nodes
                    .iter()
                    .filter_map(|&idx| self.tree_nodes.get(idx))
                    .map(|node| node.rel_path.clone())
                    .collect();
                for folder in &folders {
                    self.collapsed_folders.remove(folder);
                }
                // Group sections nested under any expanded folder are keyed `folder::name`.
                self.collapsed_groups.retain(|key| match key.rsplit_once("::") {
                    Some((folder, _)) => !folders.contains(folder),
                    None => true,
                });
            }
            Some(ListRow::GroupHeader { group_idx, parent, collapsible: true, .. }) => {
                let key = self.group_collapse_key(group_idx, parent);
                self.collapsed_groups.remove(&key);
            }
            _ => {}
        }
        self.result_overlay = false;
        self.clamp_and_snap();
    }
}
